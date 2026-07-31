# erly-ttb

Status: ready
Release: v0.1
Layer: 4 (see xtask layer map; depends on `erly-trace-events`,
`erly-etf`, `erly-symbols`)

## What this crate is

A read-only reader for Trace Tool Builder (TTB) sessions
recorded offline. Input is a TTB session directory (or, for the
per-file parsers, raw bytes); output is a typed `TtbSession`
value carrying the per-node metadata (`.ti` files), the per-node
trace files (decoded via `erly-trace-events`), and a
timestamp-ordered merge across nodes.

Two open paths are provided. The strict `open` gives a clean
`TtbSession` or a typed error -- the right shape for programmatic
readers of known-good recordings. The best-effort `open_best_effort`
gives a `TtbSession` populated with only the readable nodes and
attaches the full `SessionIntegrity` report (including broken nodes)
via `TtbSession::integrity()` -- the right shape for forensic tools
that need to surface what's wrong rather than fail before analysis
starts. Both paths share one diagnostic walker (`inspect`).

This is the second crate of phase 9's tracing slice (after
`erly-trace-events`). Forcing function: anyone analysing a
production trace recording -- post-mortem inspectors, profiling
tools, distributed-system debuggers -- works with TTB sessions,
not raw `dbg` bytes. The OTP-side path is `ttb:format/1`;
programmatic Rust callers want a typed value over the
session directory, not a stateful subprocess.

References:
`~/github/erlang/otp/lib/observer/src/ttb.erl` (`name/2` at line
468 -- per-node trace filename pattern; `do_stop/4` at line 1285
-- session-finalise path; `format/1` at line 1549 -- the
canonical reader entry point; `init_collector/4` and
`collector/4` at lines 1741-1791 -- timestamp-merge logic;
`prepare/1` at line 1636 -- `.ti` parse + pid-info table
construction; `get_term/1` at line 1874 -- the self-framed
binary reader; `timestamp/1` at line 1856 -- per-event timestamp
extraction);
`~/github/erlang/otp/lib/runtime_tools/src/observer_backend.erl`
(`ttb_make_binary/1` at lines 925-935 -- the canonical
encoder for `.ti` entries).

Oracle posture follows ADR 0008 / 0010. Per-node trace decode
inherits `erly-trace-events`'s oracle; the new oracle pin
covers the `.ti` parse and the merge ordering.

## Scope

Two surfaces: a directory entry point that walks the session
and per-file parsers that take bytes.

### Public API

```text
// ----- directory entry points ---------------------------------------

/// Open a TTB session directory (strict). Returns a typed
/// [`TtbSession`] or a typed error on the first per-node
/// metadata-shape issue. Trace-file absence is observational
/// (`read_node` surfaces it lazily); root-level orphan /
/// wrap-segment files also do not block open.
pub fn open(path: impl AsRef<Path>)
    -> Result<TtbSession, TtbError>;

/// Diagnostic walk of a TTB session directory. Returns a
/// structured report of every per-node and root-level issue
/// without short-circuiting. Only errors on read_dir() failure.
pub fn inspect(path: impl AsRef<Path>)
    -> Result<SessionIntegrity, TtbError>;

/// Returns true if the directory is plausibly a TTB session.
/// False positives are bugs; false negatives on edge inputs are
/// acceptable. Does not call open.
pub fn probe(path: impl AsRef<Path>)
    -> Result<bool, TtbError>;

/// Permissive open: returns a TtbSession with only the readable
/// nodes. The full integrity report (including broken nodes) is
/// attached via TtbSession::integrity().
pub fn open_best_effort(path: impl AsRef<Path>)
    -> Result<TtbSession, TtbError>;

/// A parsed TTB session.
#[derive(Debug, Clone)]
pub struct TtbSession {
    root: PathBuf,
    nodes: Vec<NodeEntry>,
    integrity: SessionIntegrity,
}

impl TtbSession {
    /// The session-directory root.
    pub fn root(&self) -> &Path;

    /// Every node detected in the session, in directory order.
    pub fn nodes(&self) -> &[NodeEntry];

    /// The full integrity report. Always present -- both open paths
    /// walk the directory once and attach the report.
    pub fn integrity(&self) -> &SessionIntegrity;

    /// Read all events for one node, eagerly.
    pub fn read_node(&self, node: &Atom)
        -> Result<Vec<TraceEvent>, TtbError>;

    /// Read all events across all nodes, merged in timestamp
    /// order. Each yielded event is tagged with its source
    /// node. Mirrors `ttb:format/1`'s default merge path.
    pub fn read_merged(&self)
        -> Result<Vec<NodeTraceEvent>, TtbError>;

    /// Look up a pid's recorded process info from the session's
    /// captured pid-info table. Lookup is by exact Pid match;
    /// returns the last recorded entry (last-wins, per OTP's
    /// ttb:prepare/1 semantics). Returns None if the pid is not
    /// in any node's captured table. The immutable session builds
    /// a last-wins location index at open time, so callers can use
    /// this to enrich every event without repeated metadata scans.
    pub fn resolve_pid(&self, pid: &Pid) -> Option<&PidInfo>;
}

/// Diagnostic report for a TTB session directory. Produced by
/// inspect() and attached to every TtbSession.
#[derive(Debug, Clone)]
pub struct SessionIntegrity {
    pub root: PathBuf,
    pub nodes: Vec<NodeIntegrity>,
    pub orphan_trace_files: Vec<PathBuf>,
    pub wrap_segment_files: Vec<PathBuf>,
    /// Root-level issues only (NoMetadataFiles, OrphanTraceFile,
    /// UnsupportedWrapSegment). Per-node issues live on
    /// NodeIntegrity::issues. Use all_issues() for both.
    pub issues: Vec<IntegrityIssue>,
}

impl SessionIntegrity {
    /// True iff no root-level issues and no per-node issues.
    pub fn is_complete(&self) -> bool;
    /// Iterate root-level + per-node issues in order.
    pub fn all_issues(&self) -> impl Iterator<Item = &IntegrityIssue>;
    pub fn metadata_files(&self) -> usize;
    pub fn readable_metadata_files(&self) -> usize;
    pub fn readable_nodes(&self) -> usize;
    pub fn trace_roots(&self) -> usize;
    pub fn is_ttb_session(&self) -> bool;
}

/// Per-node diagnostic from inspect().
#[derive(Debug, Clone)]
pub struct NodeIntegrity {
    pub ti_path: PathBuf,
    pub trace_path: PathBuf,
    /// Cached at inspect time -- no per-call filesystem stat.
    pub trace_present: bool,
    pub node: Option<Atom>,
    pub metadata: Option<Arc<TtbMetadata>>,
    /// Some only when both node key and trace file are present.
    pub entry: Option<NodeEntry>,
    pub issues: Vec<IntegrityIssue>,
}

/// An issue found during inspect().
#[derive(Debug, Clone)]
pub enum IntegrityIssue {
    NoMetadataFiles { root: PathBuf },
    MetadataReadFailed { path: PathBuf, source: Arc<io::Error> },
    MetadataParseFailed { path: PathBuf, source: Arc<TtbError> },
    NodeKeyMissing { path: PathBuf },
    TraceFileMissing { path: PathBuf },
    OrphanTraceFile { path: PathBuf },
    UnsupportedWrapSegment { path: PathBuf },
}

/// One node's metadata, derived from a single `<root>.ti` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeEntry {
    /// Node name (the `node` key from the `.ti` file).
    pub node: Atom,
    /// Path to the per-node binary trace file
    /// (erly-trace-events shape).
    pub trace_path: PathBuf,
    /// Parsed metadata (config keys plus pid info).
    pub metadata: Arc<TtbMetadata>,
}

/// One trace event tagged with its source node, used by the
/// merged iterator.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NodeTraceEvent {
    pub node: Atom,
    pub event: TraceEvent,
}

// ----- per-file parsers (sans-io) -----------------------------------

/// Parse a TTB metadata (`.ti`) byte slice. Returns the typed
/// session metadata.
pub fn parse_metadata(bytes: &[u8])
    -> Result<TtbMetadata, TtbError>;

/// Parsed `.ti` content. Mirrors the dict shape mnesia's
/// `interpret_binary/3` constructs:
/// - `{pid, PI}` records collect into `pid_info`.
/// - all other `{Key, Value}` pairs collect into `config`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TtbMetadata {
    /// Session config keys (`node`, `file`, `logfile`, `flags`,
    /// `handler`, `shell`, `timer`, `overload_check`, `flush`,
    /// `queue_size`, `resume`, plus any user-defined keys
    /// written via `ttb:write_trace_info/2`). Surfaced raw so
    /// callers do not couple to the open-shape value side.
    pub config: Vec<(Term, Term)>,
    /// Pid -> process info, accumulated from `{pid, PI}`
    /// records emitted at session start and on
    /// register/spawn interception.
    pub pid_info: Vec<(Pid, PidInfo)>,
}

/// One pid-info record from a `.ti` file. Variants reflect
/// `observer_backend.erl:845-864`'s shapes. Spawn-return
/// interception (`observer_backend.erl:768-791`) reduces
/// `{M, F, ArgList}` to `{M, F, length(Args)}` before writing,
/// so spawned-process pid info also flows through `Mfa`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PidInfo {
    /// `{Pid, RegisteredName}` (atom).
    Registered(Atom),
    /// `{Pid, {global, GlobalName}}`.
    Global(Term),
    /// `{Pid, {Module, Function, Arity}}` -- initial-call MFA
    /// for anonymous processes and spawn-return interception.
    Mfa { module: Atom, function: Atom, arity: u32 },
    /// Anything else; preserved verbatim.
    Other(Term),
}

// ----- error type ---------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum TtbError {
    /// Filesystem read failed.
    #[error("filesystem read of {path:?} failed: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The directory contained no `.ti` files.
    #[error("TTB session at {root:?} has no .ti metadata files")]
    NoNodes { root: PathBuf },

    /// `.ti` parse failed: input shorter than the declared
    /// frame.
    #[error("TTB metadata frame at offset {offset} declares {declared} bytes but only {remaining} remain")]
    MetadataTruncated {
        offset: usize,
        declared: usize,
        remaining: usize,
    },

    /// `.ti` parse failed: ETF decode of a frame's body failed.
    #[error("TTB metadata ETF decode at offset {offset}: {source}")]
    MetadataEtf {
        offset: usize,
        #[source]
        source: erly_etf::DecodeError,
    },

    /// `.ti` parse failed: a frame's term shape was not a
    /// `{pid, PI}` or `{Key, Value}` 2-tuple.
    #[error("TTB metadata frame at offset {offset} has unrecognised shape: {detail}")]
    MetadataFrameShape { offset: usize, detail: String },

    /// `.ti` did not record a `node` config key, so we cannot
    /// associate the trace file with a node.
    #[error("TTB metadata at {path:?} did not record a `node` key")]
    NodeKeyMissing { path: PathBuf },

    /// Per-node trace file decode failed.
    /// `TraceError` is boxed because it is a large enum (>128
    /// bytes); inlining inflates every `Result<T, TtbError>` for
    /// `clippy::result_large_err`.
    #[error("trace decode for node `{node}`: {source}")]
    Trace {
        node: Atom,
        #[source]
        source: Box<erly_trace_events::TraceError>,
    },

    /// Caller asked for a node not in the session.
    #[error("unknown node: `{name}`")]
    UnknownNode { name: Atom },
}
```

### Format details (precise)

**`.ti` framing.** Each frame is one of:

```
short form (term ETF <= 255 bytes):
  [size:u8] [etf_blob (size bytes, 131-prefixed)]

long form (term ETF > 255 bytes):
  [u8: byte_size(SB)]  -- byte length of the term_to_binary({'$size',N}) blob
  [SB: etf_blob]       -- encodes {'$size', N}, where N = byte_size(actual ETF)
  [etf_blob: actual term (N bytes)]
```

Per `observer_backend.erl:ttb_make_binary/1` (runtime_tools): when the
encoded term exceeds 255 bytes, OTP emits
`<<(byte_size(SB)):8, SB/binary, B/binary>>` where `SB =
term_to_binary({'$size', byte_size(B)})`. The leading byte is therefore
always the length of the `'$size'` blob (typically 12-22 bytes); it is
never zero. The reader (`ttb.erl:1874-1884`) reads the leading byte as a
field size, decodes one ETF term from that many bytes, and if the decoded
term is `{'$size', Sz}` reads another `Sz` bytes and decodes the actual
term; otherwise the first decoded term is the frame's term. There is no
zero-discriminator check: the distinction is made on the decoded term's
shape, not the size byte's value.

**Frame term shapes.** Per `ttb.erl:1682-1693`:

- `{pid, Info}` -- pid info, where `Info` is a 2-tuple `{Pid,
  Subject}` and `Subject` is one of: an atom (registered
  name), `{global, Name}`, or `{M, F, Arity}`. Note: OTP
  reduces `{M, F, Args}` to `{M, F, length(Args)}` in
  `observer_backend.erl:ttb_meta_tracer_loop` before writing
  to the `.ti` file; `{M, F, ArgList}` never reaches disk.
- `{Key, Value}` -- session config or user-supplied trace
  info. `interpret_binary/3` (`ttb.erl:1684-1693`) pattern-
  matches `{Key, Val}` 2-tuples and stores `Key` as the dict
  key without type restriction, so non-atom keys are preserved
  verbatim. Atom keys (`node`, `file`, etc.) are the common
  case but the decoder does not restrict the type. `Value` is
  open shape.

**Session directory layout.** Per `ttb.erl:468-471, 1368-1370,
1675-1679`:

- Session dir name: `ttb_upload_<logname>-<YYYYMMDD-HHMMSS>/`
  (or user-supplied via `{fetch_dir, Dir}`).
- Per-node trace file: `<node>-<logname>` (plain) or
  `<node>-<logname>.<N>.wrp` (wrap-log; v0.1 reads each
  segment but does not enumerate them across the wrap-roll
  -- see deferred entry).
- Per-node metadata: `<trace-file-root>.ti`. The mapping
  trace-file -> metadata is "strip the `.ti` extension and
  drop any `.<N>.wrp` counter".

**Merge ordering.** Per `ttb.erl:1741-1791`: every per-node
trace file is read independently; events are sorted by their
embedded timestamp (extracted via `timestamp/1`); events
without timestamps sort to the front. v0.1 mirrors this. No
clock-skew correction (TTB does not do it either).

## Out of scope

### Out of domain

- **Live TTB control.** `ttb:tracer/2`, `ttb:p/2`,
  `ttb:stop/1` set up tracing on a live node; this crate
  reads what they write. The control surface belongs to
  `erly-trace-blocking` (live-node, status: ready); it
  composes `erly-rpc` for the wire layer and surfaces
  BEAM-aware tracing semantics on top.
- **`ttb_last_config` / autostart files.** These live outside
  the session directory and serve TTB's resume / replay
  control flow; they do not contribute to event reconstruction.
- **Salsa, async.** ADR 0002 / 0003.
- **Logging.** Foundation crates return data; they do not
  log.

### Deferred (with engineering reason)

- **Wrap-log multi-segment enumeration.** When TTB is
  configured with `{wrap, N}`, the per-node trace file ends
  up split across `<root>.0.wrp`, `<root>.1.wrp`, ...,
  `<root>.<N-1>.wrp` segments rotating through the disk_log
  wrap mechanism. v0.1 reads exactly one segment file per
  node (the single non-wrap case). v0.1 surfaces presence
  as `IntegrityIssue::UnsupportedWrapSegment` on `inspect()`
  so partial-session tooling can flag the omission.
  *Engineering reason:* wrap-segment ordering requires reading
  the disk_log `.idx` sidecar (which `erly-disk-log` already
  parses) and threading per-segment offsets into the merge
  path. The dependency on `erly-disk-log`'s `.idx` reader
  being stable enough to depend on is the concrete blocker.
  Trigger: `erly-disk-log` reaches `ready` status.
- **Streaming merge iterator.** v0.1 returns
  `Vec<NodeTraceEvent>` from `read_merged`. *Speculative
  ergonomics:* the eager Vec is bounded by total events
  across all nodes, which for the declared workload (sessions
  up to a few hundred MB; see Performance budget) is well
  under a million events. A streaming `merged_iter() -> impl
  Iterator<...>` would re-introduce the priority-queue merge
  that `ttb:format/1` uses internally; it earns its place when
  the workload ceiling moves past the declared budget, not
  before.
- **`format_handler` projection.** TTB's format handler is a
  per-event text-rendering callback supplied to `ttb:format/2`.
  v0.1 returns the typed `TraceEvent` shape, which is the
  complete functional surface; a built-in text formatter is
  presentation sugar layered on top. *Speculative ergonomics:*
  callers wanting formatted-text rendering compose their own
  handler over the typed iterator. A built-in projection earns
  its place when a caller anchors the output shape.
- **Parse and merge Criterion benchmarks.** Repeated pid-info
  resolution is covered by `benches/pid_resolution.rs`, including
  the former linear scan as a comparison. Wider parse and merge
  benchmarks remain deferred per the deferred-benchmark pattern.
- **Hex-comparison oracle upgrade.** The oracle currently
  pins node count and event count only. Pinning the rendered
  event hex requires a bridge from the erly-ttb `TraceEvent`
  type to the `{trace, ...}` / `{trace_ts, ...}` tuple shape
  that `ttb:format/1` emits. Building that mapping across all
  `TraceEventKind` variants is a non-trivial presentation-layer
  task. *Engineering reason:* the mapping requires iterating
  all `TraceEventKind` variants and encoding each to its OTP
  dbg-tuple wire shape -- that is a separate, non-trivial
  encoding pass distinct from the decoding work in v0.1. The
  count-only oracle is a weaker but valid differential check
  for the decode-only domain this crate covers. Trigger: the
  dbg-tuple presentation bridge lands (the same encoding pass a
  format_handler projection would introduce); at that point the
  oracle upgrade is the natural companion.

## Definition of done for v0.1

- `open`, `TtbSession`, `NodeEntry`, `NodeTraceEvent`,
  `TtbMetadata`, `PidInfo`, plus `parse_metadata` implemented
  as documented.
- Per-node trace decode composes `erly_trace_events::events`
  verbatim.
- Re-exports: the full `erly-trace-events` event vocabulary
  (`TraceEvent`, `TraceEventKind`, `TraceMessage`, `Tracee`,
  `Timestamp`, `TimestampUnit`, `SeqTraceMessage`, `SeqTraceInfo`,
  `SeqEndpoint`, `SeqLabel`, `SeqSerial`, `GcInfo`, `SendTarget`,
  `ReceiveMessage`, `ExceptionClass`, `PortRunningWhat`, `Mfa`,
  `TraceError`), so destructuring `NodeTraceEvent::event` never
  requires a direct dep; `DecodeError`, `Term` (from `erly-etf`);
  `Atom`, `Pid` (from `erly-symbols`).
- Merge ordering by timestamp matches `ttb:format/1`'s
  default behaviour.
- Real-fixture corpus: at least one committed TTB session
  directory under `crates/erly-ttb/tests/fixtures/`:
  - **single-node-typical/**: one node, varied trace tags
    (call, send, receive, spawn) under the `timestamp` flag
    so events carry sortable timestamps.

  Multi-node merge coverage is unit-tested via hand-built
  `.ti` + trace bytes (two synthesised node entries with
  controlled timestamps). A real-fixture multi-node session
  is deferred: TTB's multi-node mode requires `net_kernel`
  with named nodes and remote tracing, which the standalone
  fixture-generator escript cannot reproducibly stage.
- Differential oracle (ADR 0008 / 0010) at
  `crates/erly-ttb/tests/fixtures/ttb_oracle.toml`,
  generated by `cargo xtask gen-ttb-oracle` driving
  `crates/xtask/oracles/ttb/probe.erl`. The probe drives
  `ttb:format/1` over each fixture and emits per-fixture
  TOML pinning (node count, total event count). See the
  "hex-comparison oracle upgrade" deferred entry for the
  sorted-hex-event series.
- Per-error-variant unit tests using hand-corrupted `.ti`
  bytes.
- Property test (proptest): `parse_metadata` never panics
  on arbitrary bytes.
- `inspect`, `probe`, `open_best_effort` implemented as
  documented. `SessionIntegrity`, `NodeIntegrity`,
  `IntegrityIssue` types exported. `TtbSession::integrity()`
  accessor present on all sessions (strict and best-effort).
  Per-variant integrity unit tests cover missing trace file,
  missing node key, orphan file, wrap segment, and typed-source
  parse failure assertions.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`.
- All five gates green (build, test, clippy, fmt,
  check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are user-supplied filesystem paths and bytes from the
user's own TTB recording. Same-access caveat applies. The
directory walker performs `std::fs::read_dir` and
`std::fs::read`; both errors map to `TtbError::Io` without
panicking. Per-file parsers inherit the trust model of
`erly-trace-events` (and, for the metadata file, are bounded
by the declared frame size).

## Performance budget

- Workload: post-mortem inspection of a recorded trace.
  Typical session sizes range from a few KB (a smoke-test
  recording) to a few hundred MB (a multi-minute
  multi-node session).
- Budget:
  - Metadata parse: O(metadata size). Frame headers are
    one byte each (or one byte plus a `'$size'` ETF in the
    long form); per-frame ETF decode dominates.
  - Per-node trace decode: linear in trace-file bytes,
    inherits erly-trace-events.
  - Merge: O(total events) for the in-memory sort.
  - Pid-info enrichment: expected O(1) per lookup after an
    O(metadata records) index build at session open. The index
    stores one cloned pid key and a pair of metadata offsets per
    unique pid; each `PidInfo` remains owned only by the original
    parsed metadata.
  - Memory: O(total events) during merge; O(per-node-file
    size) during decode; O(unique pids) retained by the lookup
    index.
- "Don't be embarrassing": a 100MB merged session with
  500K events completes in well under 60 seconds on a
  modern host. Cold path; benchmarks deferred.

## Test strategy

- **`tests/unit.rs` plus private session tests** (29 tests).
  Per-error-variant tests using
  hand-corrupted `.ti` blobs; per-variant integrity tests for
  missing trace file, malformed framing, multi-node merge, and
  pid-info enrichment. A 256-case generated comparison pins the
  indexed result to the previous linear last-wins scan across
  duplicates within and across nodes. A location/pointer
  regression verifies that the index has one entry per unique
  pid and borrows the retained `PidInfo` instead of copying it.
- **Criterion benchmark.** `benches/pid_resolution.rs` resolves
  all pids repeatedly in a synthetic 4-node, 2,048-pid session,
  with the former linear reference scan retained as the comparison
  baseline.
- **`tests/oracle.rs`** (1 test, ADR 0008/0010 differential
  oracle). Loads `tests/fixtures/ttb_oracle.toml` generated by
  `oracles/ttb/probe.erl` driving `ttb:format/1`; asserts
  per-fixture structural counts (node count, event count).
  Regenerate with `cargo xtask gen-ttb-oracle`.
- **`tests/properties.rs`** (1 proptest block). Arbitrary bytes
  never panic for `parse_metadata`.

## Runtime stance

Layer 4 composition crate. Per-file parsers are sans-io
(byte slice in, typed value out). Directory walker uses
`std::fs` synchronously. No tokio, no async-std, no salsa
(ADR 0003). Std-only at the public surface plus
`erly-trace-events`, `erly-etf`, `erly-symbols`,
`thiserror`. `#![forbid(unsafe_code)]`.

## Open questions

1. **Wrap-log support timing.** Deferred above. The
   multi-segment walker lands when `erly-disk-log`'s `.idx`
   reader is stable enough to depend on (the deferred entry's
   trigger). Until then, single-segment is the v0.1 contract.
2. **Pid-info enrichment.** v0.1 surfaces raw events plus the
   pid-info map; `TtbSession::resolve_pid` joins them at
   query time. Events stay wire-faithful; the `TraceEvent`
   type is not mutated. Reversible before 1.0.
3. **Per-event node tagging vs separate streams.** The
   merged shape carries `(node, event)` pairs. The
   alternative is `Vec<(Atom, Vec<TraceEvent>)>`
   (per-node groups in timestamp-merged order). v0.1
   picks the pair shape because the canonical caller
   ("walk every event in time order") matches it; the
   per-node-group shape is a cheap reversible addition
   if a workload needs it.

## Notes on design choices

- **Metadata-file framing is TTB-specific.** The `.ti` file
  is not a disk_log file; the framing is one byte of size
  followed by an ETF blob, with a long-form escape via the
  `'$size'` marker. Documenting this explicitly so future
  agents do not try to compose `erly-disk-log` here.
- **Eager Vecs at the read layer.** Matches the erly-mnesia
  shape (DCD records / DCL ops as Vecs); streaming is
  speculative ergonomics for workloads beyond the declared
  budget (see the deferred entry above).
- **No clock-skew correction.** Mirrors TTB's behaviour.
  Documented so a caller hitting cross-node timestamp
  weirdness understands it is not a erly-ttb bug.
