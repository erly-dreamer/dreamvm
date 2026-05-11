# rizer-eprof

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `rizer-symbols`)

## What this crate is

A read-only parser for the text output that OTP's `eprof` tool
writes via `eprof:log/1` together with `eprof:analyze/1,2`.
Input is a single eprof analysis text file (path or string);
output is a typed `EprofAnalysis` value carrying the per-process
or aggregate timing rows.

eprof is OTP's call-time profiler. It instruments the runtime
via `erlang:trace_pattern(_, _, [call_time])` and accumulates
per-MFA call counts and total time spent inside each function.
The `analyze/1,2` API formats the accumulated data as a
human-readable text table (per-process or total-aggregated)
to stdout and, when an `eprof:log/1` file is open, to that file.
This crate parses the file shape -- not stdout, which is
tee'd from the same source.

This is the second profiler-output crate after `rizer-fprof`.
The two are siblings -- same role (third-party tool consumes
profiler output), different format (eprof writes pre-aggregated
text; fprof writes a binary trace stream that consumers
aggregate themselves). Forcing function: consumers building
production-profiling dashboards, regression-detection harnesses,
or post-mortem analysers want to read archived eprof
outputs without re-running the profiler or parsing the text by
hand.

References:
`~/github/erlang/otp/lib/tools/src/eprof.erl` (`analyze/4`,
`print_bp_mfa/4`, `string_bp_mfa/4`, `format/3`, `s/1,2,3` at
lines 696-792 -- the canonical formatting; `log/1` at line
326 -- the file-redirect API; the format string at line 785 is
the canonical column layout). Research notes for v0.1 are in
`docs/process/eprof-research.md` (scratch doc, not part of the
permanent corpus).

Oracle posture follows ADR 0008. The differential oracle pins
the parser's output for each fixture against a deterministic
re-derivation: a probe escript drives the same `eprof` API to
emit a structured TOML reduction of the underlying `bpd` record
(`{call_count, time_us}` per MFA per process) and the rizer
parser's output is collapsed to the same shape and compared.
This sidesteps the float-formatting / column-padding instability
in the raw text by comparing on the underlying integer counts
the text is derived from.

## Scope

Two surfaces: a path entry point that reads a single eprof
analysis text file and a sans-io string parser.

### Public API

```text
// ----- format probe (ADR 0018) --------------------------------------

/// Cheap format probe. Returns `true` when `bytes` is valid UTF-8
/// and the first non-blank line starts with `"****** Process "` (Procs
/// mode) or `"FUNCTION"` (Total mode). Never allocates; inspects only
/// as many bytes as needed to find the first non-blank line prefix.
pub fn probe(bytes: &[u8]) -> bool;

// ----- entry point --------------------------------------------------

/// Open an eprof analysis text file. Returns a typed
/// [`EprofAnalysis`] holding the path and the parsed processes.
/// Total over the file shape; never panics. Errors are
/// recoverable (typed [`EprofError`]).
pub fn open(path: impl AsRef<Path>)
    -> Result<EprofAnalysis, EprofError>;

/// Parse eprof analysis text (sans-io). Same parse path
/// `open` uses.
pub fn parse(text: &str) -> Result<EprofAnalysis, EprofError>;

/// A parsed eprof analysis.
#[derive(Debug, Clone, PartialEq)]
pub struct EprofAnalysis {
    path: Option<PathBuf>,
    mode: EprofMode,
    /// One entry per process for `procs` mode; a single
    /// synthetic aggregate entry for `total` mode (see
    /// [`EprofProcess::pid`] for that case).
    processes: Vec<EprofProcess>,
}

impl EprofAnalysis {
    pub fn path(&self) -> Option<&Path>;
    pub fn mode(&self) -> EprofMode;
    pub fn processes(&self) -> &[EprofProcess];
    /// Convenience: total `(call_count, time_us)` summed across
    /// all rows in all processes.
    pub fn totals(&self) -> (u64, u64);
    /// Programmatic constructor; `path` set to `None`. For parsed
    /// analyses use `open` or `parse`.
    pub fn new(mode: EprofMode, processes: Vec<EprofProcess>) -> Self;
}

/// Which `eprof:analyze/1,2` mode produced the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EprofMode {
    /// `eprof:analyze(procs, _)`: one block per pid with a
    /// `****** Process <Pid> ...` header.
    Procs,
    /// `eprof:analyze(total, _)`: no per-process header; the
    /// file starts with the column header.
    Total,
}

/// One process block (Procs mode) or the single aggregate row
/// (Total mode).
#[derive(Debug, Clone, PartialEq)]
pub struct EprofProcess {
    /// `Some(pid)` for Procs mode; `None` for the synthetic
    /// aggregate in Total mode.
    pid: Option<EprofPid>,
    /// Percentage of profiled time the eprof header line
    /// reports for this process. `None` for Total mode (no
    /// header line).
    pct_of_total: Option<f64>,
    /// One row per MFA, in the order they appeared in the file
    /// (eprof's `sort` option determines that order).
    rows: Vec<EprofRow>,
    /// Total row at the bottom of each block.
    total: EprofTotalRow,
}

impl EprofProcess {
    pub fn pid(&self) -> Option<EprofPid>;
    pub fn pct_of_total(&self) -> Option<f64>;
    pub fn rows(&self) -> &[EprofRow];
    pub fn total(&self) -> &EprofTotalRow;
    /// Programmatic constructor for downstream simulators / test
    /// harnesses.
    pub fn new(pid: Option<EprofPid>, pct_of_total: Option<f64>,
               rows: Vec<EprofRow>, total: EprofTotalRow) -> Self;
}

/// One data row.
#[derive(Debug, Clone, PartialEq)]
pub struct EprofRow {
    pub mfa: EprofMfa,
    pub calls: u64,
    /// `~.2f` percentage from the row, no `%` sign.
    pub pct: f64,
    /// Microseconds, integer.
    pub time_us: u64,
    /// `~.2f` microseconds-per-call from the row.
    pub us_per_call: f64,
}

/// The `Total:` row at the bottom of each block. The pct slot
/// is always the literal `100.00%` in eprof output, so this
/// type omits it (consumers do not need to read it).
#[derive(Debug, Clone, PartialEq)]
pub struct EprofTotalRow {
    pub calls: u64,
    pub time_us: u64,
    pub us_per_call: f64,
}

/// MFA as eprof renders it: `module:function/arity`. eprof
/// formats with `s/1` -> `~w:~tw/~w`, so `module` and
/// `function` are atom strings (possibly single-quoted) and
/// `arity` is an integer 0..=255 (Erlang arity range, but the
/// type uses `u32` to keep the parser permissive on garbage
/// input).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EprofMfa {
    /// The module atom as printed. Quotes -- if any -- are
    /// stripped.
    pub module: Atom,
    /// The function atom as printed. Quotes -- if any -- are
    /// stripped. May contain Unicode codepoints when the file
    /// was written with `{encoding, utf8}` (always true for
    /// `eprof:log/1`).
    pub function: Atom,
    pub arity: u32,
}

impl EprofMfa {
    /// Format as `module:function/arity`. Atom names are
    /// single-quoted when required, per Erlang convention
    /// (delegating to `rizer_symbols::push_atom_name`).
    pub fn to_mfa_string(&self) -> String;
}

/// `Display` delegates to `to_mfa_string`.
impl fmt::Display for EprofMfa { ... }

/// Pid as eprof prints it: `<NodeIndex.Id.Serial>` via `~w`.
/// eprof's text loses the node atom (only the local node
/// index appears -- always 0 for non-distributed runs). The
/// raw triple is surfaced; callers that know the local node
/// atom can assemble a [`rizer_symbols::Pid`] via
/// [`EprofPid::with_node`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EprofPid {
    pub node_index: u32,
    pub id: u32,
    pub serial: u32,
}

impl EprofPid {
    /// Build a [`rizer_symbols::Pid`] using the supplied node
    /// atom. `creation` is set to `0` (eprof has no creation
    /// info; ADR 0012 permits creation==0).
    pub fn with_node(self, node: Atom) -> rizer_symbols::Pid;
}

/// `Display` writes the eprof-text shape `<node_index.id.serial>`.
/// This is eprof-specific; it is **not** the same as
/// `rizer_symbols::Pid`'s `Display` (which includes the node atom).
impl fmt::Display for EprofPid { ... }

// ----- error type ---------------------------------------------------

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum EprofError {
    /// Filesystem read failed.
    #[error("filesystem read of {path:?} failed: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::ErrorKind,  // Kind for PartialEq
    },

    /// Input bytes were not valid UTF-8. eprof always writes
    /// UTF-8 (`{encoding, utf8}`); invalid UTF-8 means the
    /// file was corrupted or written by a non-eprof source.
    #[error("input is not valid UTF-8 at byte {byte_offset}")]
    NotUtf8 { byte_offset: usize },

    /// The file shape did not match either Procs or Total mode
    /// (e.g. missing column header, missing Total row, ragged
    /// columns). The parser surfaces what line confused it.
    #[error("malformed eprof block at line {line}: {detail}")]
    Malformed { line: usize, detail: String },

    /// A row's numeric column did not parse.
    #[error("invalid number in line {line} column `{column}`: {value:?}")]
    InvalidNumber {
        line: usize,
        column: &'static str,
        value: String,
    },

    /// An MFA string did not match `module:function/arity`.
    #[error("invalid MFA at line {line}: {value:?}")]
    InvalidMfa { line: usize, value: String },

    /// A pid string did not match `<N.N.N>`.
    #[error("invalid pid at line {line}: {value:?}")]
    InvalidPid { line: usize, value: String },
}
```

(Final `EprofError::Io` uses `std::io::Error` not `ErrorKind`;
the `PartialEq` derive is dropped so the std error's
non-PartialEq nature is honoured. The example above is
illustrative.)

### Format details (precise)

**File encoding.** UTF-8 (eprof opens with `{encoding, utf8}`,
`eprof.erl:497`). Line endings: Unix LF.

**Procs mode (`analyze(procs, _)`).** Each process block:

```
\n
****** Process <Pid>    -- <pct> % of profiled time *** \n
FUNCTION   CALLS        %  TIME  [uS / CALLS]\n
--------   -----  -------  ----  [----------]\n
[<MFA>     <N>     <pct>   <us>  [<us/call>]\n]*
--------   -----  -------  ----  [----------]\n
Total:     <Tn>   100.00%  <Tus> [<us/call>]\n
```

Note the leading blank line (the format string at
`eprof.erl:706` has `\n` prefix), the literal trailing space on
the process header line before `\n`, and the literal
`100.00%` (with `%`) only on the Total row.

**Total mode (`analyze(total, _)`).** No process header at all;
the file starts directly with the column header. The same
column-header / top-separator / data-rows / bottom-separator /
Total-row structure follows.

**Empty / nothing-to-analyze.** `eprof:analyze/2` returns the
atom `nothing_to_analyze` without writing to the file when no
trace data was collected (`eprof.erl:407-409`). v0.1 treats an
empty input as a valid Procs-mode `EprofAnalysis` with zero
processes (mode is undecidable from zero bytes; we pick Procs
because that is the common case and the convenience method
`processes()` returns the empty slice either way).

**Column widths.** Dynamic; computed by eprof from the maximum
of (header label length, max data string length, total row
value length). Minimums per column: `MfaW>=8`, `CountW>=5`,
`PercW>=7`, `TimeW>=4`, `TpCW>=10`. Columns separated by two
literal spaces. The last column is wrapped in `[` ... `]`.

**Two separator rows.** Top separator (line 773) uses fixed
8/5/7/4/10-char dash strings padded to column width. Bottom
separator (line 775) uses dashes filling each column's exact
width via `lists:duplicate(N, $-)`. They are functionally
identical from a parser perspective; the parser detects rows
whose first non-blank character is `-` and ignores them.

**MFA format.** `s/1` at `eprof.erl:779` is `"~w:~tw/~w"`:
`module:function/arity`. The function atom uses `~tw`
(translation modifier) so Unicode codepoints above 127 print
as their literal UTF-8 bytes. Atoms requiring quoting (special
characters, uppercase start, keyword) appear single-quoted;
the parser strips one level of single quotes from each side.

**Numeric formats.** Integers via `~tp`. Percentages and
microseconds-per-call via `~.2f` (always two decimal places,
no `%` sign in data rows; only the Total row has the literal
`100.00%`). A leading minus is impossible in eprof output
(times and counts are non-negative) but the parser does not
enforce that -- a `-` parses as a normal signed integer / float.

## Out of scope

### Out of domain

- **Profile control.** `eprof:start/0`, `eprof:profile/1..6`,
  `eprof:start_profiling/1..3`, `eprof:stop/0`. This crate is
  read-only; control belongs to a sibling `rizer-eprof-live`
  crate at layer 5 (phase 9.5 of the roadmap, status:
  candidate). The live crate composes `rizer-rpc` for the
  wire layer, drives `eprof:start_profiling`/`analyze`,
  and feeds the captured text back through this parser.
- **The `bpd` record.** eprof's accumulated state lives in the
  gen_server. `eprof:dump_data/0` returns it as an Erlang
  term, but reading text after the fact is the public surface
  this crate covers.
- **Salsa, async.** ADR 0002 / 0003.
- **Logging.** Foundation crates return data; they do not log.

### Deferred (with engineering reason)

- **Re-running eprof to capture analysis.** Lands as
  `rizer-eprof-live` (phase 9.5, candidate -- not deferred).
  *Engineering reason for being a separate crate, not part
  of v0.1 here:* requires driving an Erlang node lifecycle
  via RPC, choosing process roots, and propagating eprof's
  gen_server errors. The crate split keeps this v0.1 reader
  layer-3 and sans-io.
- **Stdout / `analyze/0` console capture.** `eprof:analyze/0`
  prints to stdout when no log file is set. v0.1 reads files
  only. *Engineering reason:* stdout capture is a runner
  concern (subprocess), not a parser concern; the parser
  already accepts the same byte stream from any source via
  `parse(text)`.
- **`analyze/4` legacy form.** `eprof:analyze/4` exists for
  backward compatibility but the public `~/0,1,2` paths
  produce the same text. v0.1 covers the public paths
  exhaustively; the legacy path produces identical output.
- **Streaming iterator.** v0.1 returns the parsed analysis as
  a `Vec<EprofProcess>`. *Engineering reason:* eprof analysis
  files are post-aggregation -- size is bounded by
  `processes * unique_mfas`, typically thousands of rows.
  Materialised vec is well within memory.
- **Criterion benchmarks.** Per the deferred-benchmark
  pattern.

## Definition of done for v0.1

- `open`, `parse`, `EprofAnalysis`, `EprofMode`,
  `EprofProcess`, `EprofRow`, `EprofTotalRow`, `EprofMfa`,
  `EprofPid`, `EprofError` implemented as documented.
- Real-fixture corpus committed under
  `crates/rizer-eprof/tests/fixtures/`:
  - **procs-typical/**: an `analyze(procs, [])` capture from
    a `lists:foldl` workload over `lists:seq(1, 10000)`.
  - **total-typical/**: the same workload analysed with
    `analyze(total, [])`.
  - **multi-process/**: a workload spawning two child
    processes that each do small work, both visible in
    Procs-mode output.
  - **empty/**: `eprof:analyze/2` returning
    `nothing_to_analyze` (zero-byte file).
  - **filtered-empty/**: an analysis where the filter
    removes every row but the structure is preserved
    (column header, two adjacent separator rows, Total row).
- Differential oracle (ADR 0008) at
  `crates/rizer-eprof/tests/fixtures/eprof_oracle.toml`,
  generated by `cargo xtask gen-eprof-oracle` driving
  `crates/xtask/oracles/eprof/probe.erl`. The probe regenerates
  each fixture (deterministic workload) AND extracts the
  underlying `bpd` record before formatting; per fixture it
  emits TOML pinning: mode, per-process pid string + total
  call count + total time, plus per-MFA `(calls, time_us)` for
  the top 20 MFAs by call count, sorted lexically by MFA
  string. The rizer parser's output is collapsed to the same
  shape and compared.
- Per-error-variant unit tests using hand-built strings.
- Property test (proptest): `parse` never panics on
  arbitrary input strings.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
- xtask subcommands `gen-eprof-fixtures`, `gen-eprof-oracle`
  with usage strings.
- All five gates green (build, test, clippy, fmt,
  check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are user-supplied filesystem paths and strings from the
user's own eprof recording. Same-access caveat applies. The
file reader performs `std::fs::read_to_string` (which
internally validates UTF-8); errors map to `EprofError::Io` /
`EprofError::NotUtf8` without panicking. The string parser is
sans-io and accepts arbitrary text -- malformed input produces
a typed `EprofError`, never a panic.

## Performance budget

- Workload: post-mortem inspection of an eprof analysis
  text file. Sizes range from a few hundred bytes (a small
  workload) to a few hundred KB (large multi-process
  analysis with hundreds of unique MFAs).
- Budget:
  - Parse: linear in input bytes; per-row tokenisation is
    a fixed-column split. No allocation per character.
  - Memory: O(processes * rows) for the materialised vec.
- "Don't be embarrassing": a 1MB analysis file with 10,000
  rows parses in well under 100ms on a modern host. Cold
  path; benchmarks deferred per the deferred-benchmark
  pattern.

## Test strategy

- **Unit tests.** Per-error-variant tests using hand-built
  strings; per-row-shape tests for MFA / pid / numeric edge
  cases (single-quoted atoms, Unicode function names, very
  wide columns).
- **Real fixtures.** Five committed analysis text files
  generated by `oracles/eprof/probe.erl` against the pinned
  OTP toolchain (two-step `gen-eprof-fixtures` /
  `gen-eprof-oracle` pattern).
- **Differential oracle.** Per ADR 0008. The fixture
  generator builds a stable `eprof_worker` module via
  `compile:forms` so MFA strings are reproducible; without
  that, escript wraps inline lambdas in a synthetic module
  whose name embeds timestamps. The probe extracts the
  underlying `bpd` integer state (call count + microseconds)
  per MFA per process and emits TOML; the parser's output is
  collapsed the same way and compared. Comparing on integers
  rather than the formatted text avoids float-formatting
  instability and is what a tool builder would compute
  anyway. *Time-noise note:* eprof captures wall-clock
  microseconds, so the `time_us` slot differs slightly across
  regenerations. Within a single `gen-eprof-fixtures` +
  `gen-eprof-oracle` cycle the .log file and the oracle
  derive from the same `bpd` snapshot, so the oracle test
  passes deterministically. The MFA strings, call counts,
  and structural shape are reproducible across cycles.
- **Property tests.** `proptest`: arbitrary strings never
  panic for `parse`; the only non-panic path is a typed
  `EprofError` or a successful `EprofAnalysis`.

## Runtime stance

Layer 3 composition crate. `parse` is sans-io; `open` uses
`std::fs` synchronously. No tokio, no async-std, no salsa
(ADR 0003). Std-only at the public surface plus `rizer-symbols`
and `thiserror`. `#![forbid(unsafe_code)]`.

Serde is opt-in via the `serde` feature per ADR 0014. The feature
is off by default and pulls in the matching feature on
`rizer-symbols` so embedded `Atom` values deserialize through
their validating constructor. The eprof types themselves derive
serde directly -- their only invariant is structural shape (any
combination of fields the parser can produce is valid).
`EprofError` is intentionally **not** serde-derived -- errors are
returned at the call site, not persisted.

## Open questions

1. **Column truncation.** eprof's `~.Wts` precision-only
   format will hard-truncate an MFA string longer than the
   computed column width. In practice the column width is
   the max of the data so truncation cannot happen. v0.1
   does not detect or repair truncation; if a caller
   somehow produces a truncated file (manual edit) the MFA
   parser will return `EprofError::InvalidMfa`. Promote to
   a typed `EprofError::TruncatedMfa` if a real corpus
   ever surfaces the case.
2. **Total-row pct slot.** eprof always prints `100.00%`
   there. The parser checks for that literal and ignores it.
   If a future eprof prints something different, the parser
   surfaces `EprofError::Malformed` rather than silently
   accepting it.
3. **Ordering preservation.** v0.1 preserves the row order
   from the file (which reflects eprof's sort option). A
   consumer that wants a specific order should re-sort
   themselves. We do not surface "what sort option produced
   this file" -- it is not in the file.

## Notes on design choices

- **Layer-3.** Pure parser over text, no I/O dependencies on
  other rizer crates. Uses `rizer-symbols` only for `Atom`
  and the `Pid` builder helper.
- **`EprofPid` distinct from `rizer_symbols::Pid`.** The
  text loses the node atom; surfacing a synthetic
  `nonode@nohost` would be a fabrication. The triple is
  honest about what the file contains, and consumers who
  know the node assemble a `Pid` themselves.
- **Comparing on integer state, not text.** The differential
  oracle bypasses float-formatting / column-padding noise
  by extracting eprof's underlying integer state. Comparing
  on the formatted text would couple us to eprof's printer
  in ways neither of us cares about.
- **No `EprofError::TruncatedMfa` at v0.1.** Premature; the
  case is not in any real corpus. Lands when a consumer
  surfaces it.
- **Single Vec instead of streaming.** Matches the rest of
  the toolbox; eprof analyses are bounded.
- **Header line trailing space.** eprof's `****** Process` line
  has a literal trailing space before the newline. The
  parser does not rely on a specific trailing-space count;
  it parses the line as `^\*+ Process (<pid>) +-- (<pct>) %
  of profiled time \*+\s*$` (regex notation only -- the
  implementation uses byte-by-byte matching).
