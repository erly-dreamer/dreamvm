# erly-fprof

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `erly-trace-events`,
`erly-etf`, `erly-symbols`)

## What this crate is

A read-only reader for fprof trace files (`fprof.trace` and
peers) recorded offline via `fprof:trace/2` and
`fprof:profile/1`. Input is a single trace file (path or bytes);
output is a typed `FprofProfile` value carrying the decoded
event stream in the fprof dialect.

The fprof trace file shares the binary `dbg` framing
(`erly-trace-events::frames`) with TTB and `dbg:trace_client`,
but the call records carry an extra `{cp, CP}` annotation
recording the caller's return address. This annotation is what
fprof's profiling step uses to reconstruct the call stack when
computing per-function timings. It is fprof-specific and not
present in plain `trace_ts` recordings, so the term decode
cannot be inherited from `erly-trace-events::events`; this
crate composes `frames()` for framing and decodes the
fprof-dialect terms itself.

This is the third crate of phase 9's tracing slice (after
`erly-trace-events` and `erly-ttb`). Forcing function:
callers building flamegraph exporters, custom timing
dashboards, post-mortem profilers, or per-MFA aggregations want
the parsed fprof event stream directly rather than driving fprof
through a subprocess and parsing its text analysis. The
aggregation step (replicating `fprof:analyse/1`'s `(cnt, acc,
own)` callgraph computation) ships alongside the event-stream
surface as `FprofAnalysis` / `MfaTiming` -- see *Public API*.

References:
`~/github/erlang/otp/lib/tools/src/fprof.erl` (`trace_handler/4`
at lines 2345-2547 -- the canonical event vocabulary; `trace_on/3`
at line 2115 and `tracer_loop/2` at line 2187 -- shows how the file is
written; `do_analyse_1/2` at line 3117 -- the aggregation
logic this crate does *not* replicate);
`~/github/erlang/otp/lib/runtime_tools/src/dbg.erl`
(`read_term/2` at lines 2667-2693 -- the binary framing this
crate inherits via `erly-trace-events::frames`). The aggregation
state machine is independently implemented and checked against
`fprof:analyse/1`; it does not invoke OTP at runtime.

Oracle posture follows ADR 0008 / 0010. Framing decode inherits
`erly-trace-events`'s oracle. The new oracle pin covers the
fprof-dialect term decode by driving `dbg:trace_client(file,
...)` with a counting handler against the same fixture and
comparing per-tag event counts plus per-MFA call counts to our
parser's output.

## Scope

Three surfaces: a cheap structural probe for format detection, a
path entry point that reads a single trace file, and a sans-io
byte-slice parser.

### Public API

```text
// ----- format probe (ADR 0018) --------------------------------------

/// Cheap structural probe for format detection (ADR 0018).
/// Returns `true` when `bytes` look like an fprof trace file:
/// Op==0, SMALL_TUPLE_EXT, arity >= 4. Mutually exclusive with
/// `erly_trace_events::probe` -- any bytes accepted here are
/// rejected there. Never panics, never allocates, never parses.
pub fn probe(bytes: &[u8]) -> bool;

// ----- entry point --------------------------------------------------

/// Open an fprof trace file. Returns a typed [`FprofProfile`]
/// holding the path and the decoded event stream. Total over
/// the file shape; never panics. Errors are recoverable
/// (typed [`FprofError`]).
pub fn open(path: impl AsRef<Path>)
    -> Result<FprofProfile, FprofError>;

/// Parse fprof trace bytes (sans-io). Fail-fast: returns the first
/// framing or ETF error encountered. For resilient streaming over
/// corrupted or truncated files use `iter_events`.
pub fn parse(bytes: &[u8])
    -> Result<Vec<FprofEvent>, FprofError>;

/// Streaming iterator over fprof trace bytes with byte-level resync
/// (ADR 0020).  Yields `StreamItem<FprofEvent, FprofError>`:
/// - `Event(ev)`: a decoded fprof event.
/// - `Error(e)`: structural decode failure -- a well-framed Op==0
///   body that failed ETF decode, OR a recognised tag whose
///   tuple shape / field types did not match. The iterator continues
///   from the next frame.
/// - `Corruption { bytes_skipped, cause }`: framing was lost; the
///   scanner found the next candidate frame header.  Treat the gap
///   as a timing discontinuity.
///
/// Unknown TAG atoms (forward-compat hatch for OTP additions) surface
/// as `FprofEvent::Unknown` inside `StreamItem::Event`. Structural
/// failures on known shapes go to `StreamItem::Error`.
pub fn iter_events(bytes: &[u8]) -> EventStream<'_>;

pub struct EventStream<'a> { /* private */ }

impl<'a> Iterator for EventStream<'a> {
    type Item = StreamItem<FprofEvent, FprofError>;
    fn next(&mut self) -> Option<Self::Item>;
}

// Re-exported from erly-trace-events for caller ergonomics.
pub use erly_trace_events::StreamItem;

// Re-exported from erly-symbols so callers pattern-matching on
// `FprofEvent` / `FprofMfaArgs` can name the identity types
// without a direct dep on that crate.
pub use erly_symbols::{Atom, Mfa, Pid};

/// A parsed fprof profile.
#[derive(Debug, Clone)]
pub struct FprofProfile {
    path: PathBuf,
    events: Vec<FprofEvent>,
}

impl FprofProfile {
    /// The file the events were decoded from.
    pub fn path(&self) -> &Path;

    /// The decoded event stream in file order.
    pub fn events(&self) -> &[FprofEvent];

    /// Consume the profile and yield the owned event stream.
    pub fn into_events(self) -> Vec<FprofEvent>;

    /// Infer which trace-flag categories were active when the
    /// recording was made by walking the decoded event stream.
    /// Pure inference; no metadata sidecar. See [`ObservedFlags`].
    pub fn observed_flags(&self) -> ObservedFlags;
}

// ----- event shape --------------------------------------------------

/// One event from an fprof trace file. Variants mirror the
/// `trace_ts` tags `fprof:trace_handler/4` recognises.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FprofEvent {
    /// `{trace_ts, Pid, call, MFA, {cp, CP}, TS}`. Distinct
    /// from a plain trace-file call record by the `{cp, CP}`
    /// element. `caller` is `None` when the trace shows the
    /// call was made from the top of the stack
    /// (`{cp, undefined}`).
    Call {
        pid: Pid,
        callee: Mfa,
        caller: Option<Mfa>,
        timestamp: Timestamp,
    },

    /// `{trace_ts, Pid, return_to, MFA | undefined, TS}`. The
    /// process returned to `target`; `None` matches
    /// `undefined` (return to top-of-stack).
    ReturnTo {
        pid: Pid,
        target: Option<Mfa>,
        timestamp: Timestamp,
    },

    /// `{trace_ts, Pid, in, MFA | 0, TS}`. The scheduler ran
    /// the process; `None` matches `0` (process scheduled
    /// at top-level).
    In {
        pid: Pid,
        mfa: Option<Mfa>,
        timestamp: Timestamp,
    },

    /// `{trace_ts, Pid, out, MFA | 0, TS}`.
    Out {
        pid: Pid,
        mfa: Option<Mfa>,
        timestamp: Timestamp,
    },

    /// `{trace_ts, Pid, gc_*_start, Info, TS}`. `Info` is the
    /// raw OTP-supplied descriptor (heap/stack sizes etc.);
    /// preserved verbatim for callers that want to surface
    /// it.
    GcStart {
        pid: Pid,
        kind: GcKind,
        info: Term,
        timestamp: Timestamp,
    },

    /// `{trace_ts, Pid, gc_*_end, Info, TS}`.
    GcEnd {
        pid: Pid,
        kind: GcKind,
        info: Term,
        timestamp: Timestamp,
    },

    /// `{trace_ts, Pid, spawned, Parent, MFArgs, TS}`
    /// (OTP >= 19) or `{trace_ts, Pid, spawn, Child, MFArgs,
    /// TS}` (pre-19). `pid` is the new process; `parent` is
    /// the spawning process. `init` is the
    /// initial-call MFA (arity form) or MFArgs (arg-list
    /// form), depending on whether the recording used the
    /// `arity` flag.
    Spawned {
        pid: Pid,
        parent: Pid,
        init: FprofMfaArgs,
        timestamp: Timestamp,
    },

    /// `{trace_ts, Pid, exception_from, {M,F,A}, {Class,Value}, TS}`.
    /// Class is `error`, `exit`, or `throw`; `value` is the raw
    /// exception term. Produced when a function is traced with a
    /// `{exception_trace}` match-spec action. Before this variant
    /// existed, these events routed to `Unknown`, silently corrupting
    /// aggregation engines (the function was never popped from the
    /// call stack).
    ExceptionFrom {
        pid: Pid,
        mfa: Mfa,
        class: erly_trace_events::ExceptionClass,
        value: Term,
        timestamp: Timestamp,
    },

    /// `{trace_ts, Pid, exit, Reason, TS}`.
    Exit {
        pid: Pid,
        reason: Term,
        timestamp: Timestamp,
    },

    /// `{drop, N}` framing-level event (op==1) or in-band
    /// `{drop, N}` term: `N` trace messages were dropped
    /// under load. Surfaced as a typed variant so callers
    /// can detect timing-invalidating gaps.
    Drop { dropped: u32 },

    /// `trace_ts` event with an unrecognised tag. Preserved
    /// verbatim. Forward-compatible with future OTP additions
    /// (e.g. port-related trace tags) without forcing a
    /// `FprofError` on otherwise-decodable files.
    Unknown { term: Term },
}

/// GC variant. fprof emits three name pairs across OTP
/// versions; this crate folds them into a single `kind` slot
/// plus a [`GcKind`] tag for forward compatibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GcKind {
    /// `gc_minor_start` / `gc_minor_end` (OTP >= 19).
    Minor,
    /// `gc_major_start` / `gc_major_end` (OTP >= 19).
    Major,
    /// `gc_start` / `gc_end` (OTP < 19, or non-generational
    /// runtimes).
    Unspecified,
}

/// MFA in arity form. The canonical [`erly_symbols::Mfa`] per
/// ADR 0019; this crate re-uses it without a local alias.
///
/// MFA-or-MFArgs. fprof's recording flags include `arity`
/// (default-on for trace recording, default-off for spawn
/// records); both shapes appear, depending on the call site
/// and the recording flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FprofMfaArgs {
    /// `{Module, Function, Arity}`.
    Arity(Mfa),
    /// `{Module, Function, ArgList}`. The arg list is
    /// preserved as raw `Term`s; callers wanting typed
    /// argument projection can walk it themselves.
    Args {
        module: Atom,
        function: Atom,
        args: Vec<Term>,
    },
}

// ----- error type ---------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum FprofError {
    /// Filesystem read failed.
    #[error("filesystem read of {path:?} failed: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// Framing-layer error (shape, truncation, ETF decode at
    /// the framing layer). Boxed because `TraceError` is a
    /// large enum (>128 bytes); inlining inflates every
    /// `Result<T, FprofError>` for `clippy::result_large_err`.
    #[error("framing decode at frame {frame_index}: {source}")]
    Framing {
        frame_index: usize,
        #[source]
        source: Box<erly_trace_events::TraceError>,
    },

    /// ETF decode of a frame's body failed.
    #[error("ETF decode at frame {frame_index}: {source}")]
    Etf {
        frame_index: usize,
        #[source]
        source: erly_etf::DecodeError,
    },

    /// A frame's term was a tuple whose shape is structurally
    /// invalid for the fprof dialect. This fires for: an empty
    /// tuple, a non-atom tag slot, a known tag carrying the
    /// wrong payload length (`gc`, `exit`, `return_to`, `in`,
    /// `out`), and a bare `{trace, ...}` tuple lacking the `_ts`
    /// suffix (fprof always sets the timestamp flag). A term
    /// that is not a tuple at all, or carries an unrecognised
    /// tag, is preserved verbatim in `FprofEvent::Unknown`
    /// rather than erroring.
    #[error("frame {frame_index} term has invalid shape: {detail}")]
    FrameShape { frame_index: usize, detail: String },

    /// A field within a recognised event tag had an
    /// unexpected shape (e.g. a `call.cp` slot held a term
    /// that was neither `{cp, MFA}` nor `{cp, undefined}`).
    /// A non-pid tracee in slot 1 of a `trace_ts` tuple is
    /// not a `FieldShape` error: it is routed to
    /// `FprofEvent::Unknown` as a forward-compat hatch for
    /// port-related and other unmodelled trace event types
    /// that share the `trace_ts` outer tag.
    #[error("frame {frame_index} field `{field}` has invalid shape: {detail}")]
    FieldShape {
        frame_index: usize,
        field: &'static str,
        detail: String,
    },
}

// ----- observed flags -----------------------------------------------

/// Trace-flag categories inferred from the decoded event stream.
/// Pure inference; no metadata sidecar. Each field is `true` iff at
/// least one event of that category appeared in the stream.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ObservedFlags {
    pub call: bool,
    pub return_to: bool,
    /// Implied by `in`/`out` scheduling events.
    pub running_procs: bool,
    /// Implied by `spawned` / `spawn` events.
    pub procs_spawn: bool,
    /// Implied by `exit` events.
    pub procs_exit: bool,
    pub garbage_collection: bool,
    /// Present when `exception_trace` match-spec actions were active.
    pub exception_from: bool,
    pub drop: bool,
}

// ----- call-cost aggregator -----------------------------------------

/// Per-MFA timing entry.
pub struct MfaTiming {
    /// Number of times the function was called in the trace.
    pub cnt: u64,
    /// Accumulated time including callee time (microseconds).
    pub acc: i64,
    /// Own time excluding callee time (microseconds).
    pub own: i64,
}

/// Global per-MFA analysis; replicates `fprof:analyse/1` `{totals, true}`
/// output. Keyed by [`Mfa`] for real functions and by name string for
/// pseudo-functions (`"suspend"`, `"garbage_collect"`).
pub struct FprofAnalysis { /* private */ }

impl FprofAnalysis {
    /// Return timing for the given MFA, if it appeared in the trace.
    pub fn mfa(&self, key: &Mfa) -> Option<&MfaTiming>;
    /// Return timing for a pseudo-function by name.
    pub fn pseudo(&self, name: &str) -> Option<&MfaTiming>;
    /// Iterate over all real-function entries.
    pub fn iter_mfa(&self) -> impl Iterator<Item = (&Mfa, &MfaTiming)>;
    /// Iterate over all pseudo-function entries.
    pub fn iter_pseudo(&self) -> impl Iterator<Item = (&&'static str, &MfaTiming)>;
    /// Compute the global per-MFA analysis from a decoded event stream.
    /// Returns `Err(FprofAnalysisError::InconsistentTrace)` when the
    /// event stream contains a stack transition that cannot arise in a
    /// well-formed fprof trace (mirrors the `{inconsistent_trace_data,
    /// ...}` throws in OTP's `trace_call` / `trace_return_to` /
    /// `trace_in` call-stack helpers -- `fprof.erl:2596, 2772, 2920` --
    /// that `trace_handler/4` dispatches to).
    pub fn compute(events: &[FprofEvent]) -> Result<Self, FprofAnalysisError>;
}

/// Errors returned by [`FprofAnalysis::compute`].
///
/// The analysis state machine mirrors OTP's call-stack helpers
/// (`trace_call` / `trace_return_to` / `trace_in` at `fprof.erl:2596`,
/// `2772`, `2920`) that `trace_handler/4` dispatches to. OTP throws
/// `{inconsistent_trace_data, Module, Line, Context}` for trace
/// shapes that cannot arise in a well-formed fprof trace file;
/// this enum maps those sites to a typed Rust error.
pub enum FprofAnalysisError {
    /// The trace stream contains an event whose stack state is
    /// inconsistent with what OTP's `fprof` state machine allows.
    ///
    /// Typical cause: a non-fprof trace file fed to this parser,
    /// or a `Call` / `ReturnTo` / `In` / `GcEnd` event that
    /// arrives while the per-pid stack is in an unexpected state
    /// (suspended, garbage-collecting, or a non-suspend top on a
    /// scheduling `in` event).
    InconsistentTrace {
        pid: erly_symbols::Pid,
        /// Short description of which OTP check was violated.
        context: &'static str,
        /// Display name of the stack-top entry that was unexpected.
        stack_top: String,
    },
}
```

### Format details (precise)

**File framing.** Inherited from `erly-trace-events::frames`.
Each frame is one of:

```
[op:u8] [size:u32be] [body:bytes(size)]
op = 0  -> body is an ETF-encoded term
op = 1  -> no body; size is a drop count
```

See `dbg.erl:2667-2693`. fprof always writes via `dbg`'s file
tracer (`fprof.erl:1651, 2163-2164`), so the framing is
identical to a TTB per-node trace file or a raw
`dbg:trace_port(file, ...)` recording.

**fprof-dialect call record.** Per `fprof.erl:2351-2373`:

```erlang
{trace_ts, Pid::pid(), call,
 {M::atom(), F::atom(), Arity::non_neg_integer()},
 {cp, {M2::atom(), F2::atom(), Arity2::non_neg_integer()} | undefined},
 TS::{integer(), integer(), integer()}}
```

A 6-tuple. The `{cp, CP}` element is what distinguishes a fprof
trace from a plain trace recording; plain recordings have a
5-tuple call record without the `cp` annotation. The arg-list
form (`{M, F, Args}`) appears when the `arity` flag is off;
v0.1 accepts both per the variant union.

**Other recognised tags.** All consumed by
`fprof:trace_handler/4`:

- `return_to` (5-tuple): `{trace_ts, Pid, return_to, MFA | undefined, TS}`.
- `in` / `out` (5-tuple): scheduling, `MFA` slot is `0` for
  top-level.
- `gc_minor_start` / `gc_major_start` / `gc_start` and the
  matching `_end` tags (5-tuple): `Info` slot is the
  GC-supplied descriptor, preserved verbatim.
- `spawned` / `spawn` (6-tuple): pre-OTP-19 used `spawn`,
  OTP >= 19 uses `spawned`; both are decoded into
  `FprofEvent::Spawned`.
- `exit` (5-tuple): `Reason` is open shape, preserved as
  `Term`.
- `register` / `unregister` / `link` / `unlink` /
  `getting_linked` / `getting_unlinked` / `send` /
  `send_to_non_existing_process` / `'receive'`: surfaced as
  `FprofEvent::Unknown` in v0.1. `fprof:trace_handler/4`
  accepts these (lines 2497-2543) but they do not contribute
  to profiling. *Engineering reason for not splitting them
  into typed variants:* fprof does not surface them in its
  own analysis; modelling them here without a caller is
  costume.

**Plain `trace` (no `_ts`) records.** `fprof:tracer_loop/2`
accepts both `{trace, ...}` and `{trace_ts, ...}` (lines
2189-2192) but always sets the `timestamp` flag (lines
2143-2148), so every record in a fprof-generated file is
`trace_ts`. A plain `trace` record (5-tuple instead of 6) is
therefore **rejected** with a `FrameShape` error: synthesising
a zero timestamp would silently corrupt timing analysis, which
the resilience discipline forbids (no coercion of malformed
input at a format boundary). Because fprof always sets the
`timestamp` flag, a real fprof recording never contains them.

**Timestamp shape.** `{MegaSec, Sec, MicroSec}` (now-style).
Decoded via `erly_trace_events::Timestamp::NowStyle`.

## Out of scope

### Out of domain

- **Trace recording / control.** `fprof:trace/2`,
  `fprof:profile/1` start tracing on a live node; this crate
  reads what they write. The control surface belongs to a
  sibling `erly-fprof-blocking` crate at layer 5 (live-node of
  the roadmap, status: ready). The blocking crate composes
  `erly-rpc` for the wire layer and feeds captured trace
  files back through this parser.
- **`fprof.profile` (intermediate ETS dump).** Written by
  `fprof:save_profile/1` via `ets:tab2file/2`; an opaque,
  undocumented, OTP-version-coupled ETS dets format. Not a
  public input format -- `fprof:load_profile/1` is the only
  documented reader, and round-tripping through it requires
  driving fprof itself.
- **Format-handler callback.** fprof's analyser allows a
  custom callback for emit-time formatting. Reading the
  recorded events does not need it.
- **Typed variants for non-profiling trace tags.**
  `register`, `link`, `send` etc. appear in an fprof trace
  but are not part of fprof's *profiling* surface (its
  analyser does not consume them); this crate preserves them
  as `FprofEvent::Unknown` rather than dropping them. Giving
  them dedicated typed variants is general trace-forensics
  work -- `erly-trace-events`'s domain, not the fprof profiling
  reader's. `erly-trace-events` already types these tags
  (`Register`, `Link`, `Send`, etc.); a caller wanting every
  BEAM trace tag typed reaches for it. Here `Unknown` is the
  faithful, lossless representation.
- **Salsa, async.** ADR 0002 / 0003.
- **Logging.** Foundation crates return data; they do not
  log.

### Deferred (with engineering reason)

- **Analysis-text reader.** `fprof:analyse/1` writes a
  pretty-printed Erlang source-text file (default
  `fprof.analysis`). v0.1 does not parse it. *Engineering
  reason:* parsing Erlang source via `erl_scan`/`erl_parse`
  is a separate engineering lift, and the caller profile
  for v0.1 is "read the trace and aggregate yourself" not
  "read fprof's pre-aggregated text". Lands when a caller
  surfaces with archived analysis files but no original
  trace.
- **Wrap-log multi-segment enumeration.** fprof's tracer can
  in principle be configured with `dbg`'s `{wrap, ...}` flag;
  v0.1 reads exactly one trace file. *Engineering reason:*
  the same as in `erly-ttb`: wrap-segment ordering requires
  `erly-disk-log`'s `.idx` reader and per-segment
  threading. Lands when a caller with a multi-segment
  fprof recording surfaces.
- **Parse Criterion benchmarks.** Deep analysis unwind is covered
  by `benches/deep_unwind.rs`. Wider parsing benchmarks remain
  deferred per the deferred-benchmark pattern.
- **Trace metadata sidecar (deferred, not declined).**
  The trace file itself carries no active trace-flag set, OTP
  version, or host details -- that gap is on the OTP side, not
  ours. `observed_flags()` covers the inference case for flag
  detection. A richer sidecar format (e.g., a `.meta` file
  recorded alongside the trace at collection time) would let
  engines surface precision findings ("OWN time includes
  scheduler wait because `running_procs` was off"). Defining a
  new file format without a caller driving the shape risks
  over-fitting; the inference path covers the detectable cases
  today. Tracked in the companion toolkit's fprof wishlist.

## Definition of done for v0.1

- Re-exports: `DecodeError`, `Term` (from `erly-etf`); `Atom`, `Mfa`,
  `Pid` (from `erly-symbols`); `TraceError` (from `erly-trace-events`,
  sourced by `FprofError::Framing`).
- `open`, `parse`, `FprofProfile`, `FprofEvent`, `Mfa`,
  `FprofMfaArgs`, `GcKind`, `FprofError` implemented as
  documented.
- Framing decode composes `erly_trace_events::frames`
  verbatim.
- Real-fixture corpus: at least one committed fprof trace
  file under `crates/erly-fprof/tests/fixtures/`:
  - **prime-fold-typical/**: a recording of
    `lists:foldl(fun count_if_prime/2, 0, lists:seq(1, 500))`
    where `is_prime/1` is recursive. Exercises call /
    return_to / spawn / in / out / gc / exit. Recorded
    against the `mise.toml`-pinned OTP toolchain.
- Differential oracle (ADR 0008 / 0010) at
  `crates/erly-fprof/tests/fixtures/fprof_oracle.toml`,
  generated by `cargo xtask gen-fprof-oracle` driving
  `crates/xtask/oracles/fprof/probe.erl`. The probe drives
  `dbg:trace_client(file, FixturePath)` with a counting
  handler against each fixture and emits per-fixture TOML
  pinning: per-tag event counts (e.g. `{call, 1234}`,
  `{return_to, 1234}`), total event count, per-MFA call
  counts (top 20 by count, sorted lexically by MFA string),
  and -- via `kind = "analysis"` entries -- per-MFA `cnt /
  acc_us / own_us` triples captured from `fprof:analyse/1`'s
  `{totals, true}, {details, false}, no_callers` output. The
  analysis-tier differential asserts `FprofAnalysis::compute`
  reproduces those numbers exactly.
- Per-error-variant unit tests using hand-corrupted bytes.
- Property test (proptest): `parse` never panics on
  arbitrary bytes.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
- All five gates green (build, test, clippy, fmt,
  check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are user-supplied filesystem paths and bytes from the
user's own fprof recording. Same-access caveat applies. The
file reader performs `std::fs::read`; errors map to
`FprofError::Io` without panicking. The byte parser is
sans-io and inherits `erly-trace-events`'s framing trust
model.

## Performance budget

- Workload: post-mortem inspection of an fprof trace
  recording. Typical sizes range from a few KB (smoke-test)
  to a few hundred MB (multi-minute production capture).
- Budget:
  - Parse: linear in trace-file bytes; per-frame ETF decode
    dominates. Inherits framing performance from
    `erly-trace-events`.
  - Memory: O(total events) for the materialised Vec.
  - Analysis: one stack per live pid, with memory proportional
    to total active call depth. Event handlers temporarily move
    the pid's existing map entry into owned local state, mutate
    its nested Vecs in place, and reinsert it. The pid key and
    stack buffers are therefore reused instead of deep-cloned
    on every event. Unwind locates the target before changing
    state, then charges frames rear-to-front with a borrowed
    membership set in expected O(stack depth). It is iterative,
    does not clone the stack for a missing-target rollback, and
    does not consume the Rust call stack.
- "Don't be embarrassing": a 100MB trace with ~500K events
  parses in well under 30 seconds on a modern host. Cold path;
  deep analysis unwind has dedicated benchmark coverage.

## Test strategy

- **Unit tests.** Per-error-variant tests using hand-built
  byte sequences; per-event-variant tests using hand-built
  ETF blobs framed manually. Inline test modules:
  `src/flags.rs` (10 tests): `ObservedFlags` inference for
  each flag category; `src/parse.rs` (35 tests): per-event-
  tag decode, timestamp decode, edge cases.
- **Real fixtures.** One committed trace file generated by
  `oracles/fprof/probe.erl` against the pinned OTP toolchain
  (two-step `gen-fprof-fixtures` / `gen-fprof-oracle`
  pattern).
- **Differential oracle.** `tests/oracle.rs` (1 test,
  iterates full fixture set). Per ADR 0008 / 0010. Probe
  drives `dbg:trace_client/2` over each fixture and emits
  per-tag counts plus per-MFA call counts; erly-fprof's
  parser output is collapsed the same way and compared.
- **Analysis-tier differential.** `tests/analysis.rs`
  (23 tests): per-MFA timing aggregation correctness,
  analysis state-machine edge cases (suspend /
  garbage_collect pseudo-functions, stack depth, timestamp
  ordering), and a 512-case generated nested-call property
  checked against independent CNT / ACC / OWN formulas. An
  internal buffer-identity regression also verifies that taking
  and replacing an existing process stack preserves the outer
  and nested Vec allocations. A separate 256-case recursive OTP
  reference covers multi-level unwind with duplicates, missing
  and undefined targets, and both pseudo frames; a 100,000-entry
  regression pins heap-safe iteration and a missing-target test
  pins no-clock-mutation plus buffer reuse. Covers the DoD
  requirement that
  `FprofAnalysis::compute` reproduces `fprof:analyse/1`
  numbers exactly.
- **Criterion benchmark.** `benches/deep_unwind.rs` measures
  complete analysis of 64- and 2,048-frame nested traces.
- **Error-path tests.** `tests/error_paths.rs` (3 tests):
  per-`FprofError` variant reachability via hand-crafted
  corrupt bytes.
- **Streaming tests.** `tests/streaming.rs` (4 tests):
  `iter_events` streaming correctness -- clean fixture parity
  with `parse`, truncated fixture events-then-error behavior,
  corrupted-middle resync via `StreamItem::Corruption`, and
  structural parse failures surfacing as `StreamItem::Error`.
- **ADR 0018 probe tests.** `tests/probe.rs` (18 tests):
  positive cases for committed fixture shapes; negative
  cases for 14 foreign formats.
- **Property tests.** `tests/property.rs` (2 tests).
  `proptest`: arbitrary bytes and frame-shaped bytes never
  panic for `parse`.

## Runtime stance

Layer 3 composition crate. `parse` is sans-io; `open` uses
`std::fs` synchronously. No tokio, no async-std, no salsa
(ADR 0003). Std-only at the public surface plus
`erly-trace-events`, `erly-etf`, `erly-symbols`,
`thiserror`. `#![forbid(unsafe_code)]`.

## Open questions

1. **Aggregator landing shape -- resolved.** Landed as option
   (a): an `analysis` module in this crate exposing
   `FprofAnalysis::compute`, differential-tested against
   `fprof:analyse/1` per ADR 0008. A split to a separate
   `erly-fprof-analyse` layer-4 crate stays available if the
   aggregation surface grows substantially; no caller has
   surfaced demand for it.
2. **`Pid` creation==0 interaction.** Resolved by ADR 0012.
   `Pid::new` now accepts `creation==0`; the fixture generator
   no longer starts `net_kernel` before recording.
3. **Plain `trace` (no `_ts`) timestamping.** *Resolved.* A
   `trace` record without a timestamp slot is rejected with a
   `FrameShape` error rather than decoded with a fabricated
   zero timestamp -- silently synthesising timing data would
   corrupt the analysis. fprof's tracer always sets the
   `timestamp` flag, so a real recording never contains them;
   if one ever does it surfaces the typed error, not coerced
   data.

## Notes on design choices

- **Layer-3 instead of layer-4.** Despite reusing
  `erly-trace-events`, this crate is layer 3 because it
  composes only the framing (`frames()`) layer, not the
  full `events()` decode. The fprof-dialect term decode is
  novel work owned by this crate. Same composition shape as
  other layer-3 crates that share underlying primitives.
- **Single Vec instead of streaming.** Matches the
  erly-mnesia / erly-ttb shape; streaming is the deferred
  follow-on once a workload demands it.
- **Unknown variant for non-profiling tags.** Forward-
  compatibility with future OTP additions (e.g. new port
  trace tags) without forcing every recognised-but-
  irrelevant tag into the typed enum.
- **`{cp, CP}` annotation modelled as `caller: Option<Mfa>`.**
  Callers thinking about fprof traces think in terms of
  "callee called by caller", not in terms of "the cp
  annotation"; the typed shape matches the mental model.
  `caller == None` matches the `{cp, undefined}` case
  (top-of-stack call).
