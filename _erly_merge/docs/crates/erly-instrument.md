# erly-instrument

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `erly-etf` and
`erly-symbols`)
Peer-OTP: 27.0+ (public docs describe OTP 27+ histogram bucket
semantics; OTP 26 used different bucket slot formulas)

## What this crate is

A read-only decoder for the structured terms returned by
`instrument:allocations/0,1` and `instrument:carriers/0,1`.
`instrument` is OTP's allocator-introspection module: a
runtime_tools facility that scans the BEAM allocator state and
returns block-size histograms (allocations) and per-carrier
summaries (carriers). Like cprof and msacc, results are returned
in-process as Erlang terms; there is no on-disk file format.
To consume them post-mortem, callers serialise the result via
`term_to_binary/1` and persist the bytes; this crate decodes
those bytes (or any equivalent ETF-encoded term, or a pre-decoded
`erly_etf::Term`) into typed [`Allocations`] / [`Carriers`]
values.

This is the fifth runtime-tools-output crate, paired with
`erly-msacc` (microstate accounting), `erly-cprof` (call
counters), `erly-eprof` (process timing text), and `erly-fprof`
(binary trace stream). Forcing function: tool builders writing
memory-pressure dashboards, allocator-tuning analysers, and
forensic memory-leak investigators want to read archived
`instrument` outputs without re-running the BIFs or driving an
Erlang shell.

References:
- `~/github/erlang/otp/lib/runtime_tools/src/instrument.erl`
  (lines 64-87 declare `block_histogram()` and
  `allocation_summary()`; lines 274-283 declare
  `carrier_info_list()`).
- `~/github/erlang/otp/erts/emulator/beam/erl_alloc.types`
  (the canonical type-name catalogue; new entries land in nearly
  every OTP minor release).
- `~/github/erlang/otp/erts/emulator/beam/erl_alloc_util.c`
  (lines 7804-7838 build the block histogram tuple; lines
  8111-8198 build the carrier 6-tuple).

Oracle posture follows ADR 0008. The differential oracle pins
the parser's structural output for a curated set of fixtures.
The probe escript drives `instrument:allocations/1` /
`instrument:carriers/1` against deterministic option maps,
captures `term_to_binary(Result)` bytes, decodes them via OTP's
`binary_to_term/1`, and emits a TOML reduction the parser is
collapsed against. Exact-equal value comparison is not in
scope: counts and sizes drift run-to-run since the BEAM
emulator's own allocator state changes between captures even
for a fixed workload. The oracle compares *shape* --
histogram-start, histogram width, sorted origin atoms (for
allocations), allocator-type histogram (for carriers),
unscanned bytes presence flag -- which is deterministic for a
fixed `histogram_width` plus OTP version.

## Scope

Two surfaces, one per BIF: an `Allocations` decoder and a
`Carriers` decoder. Each takes either ETF-encoded bytes or a
pre-decoded `erly_etf::Term`. Both BIFs return `{ok, ...} |
{error, not_enabled}`; the parsers surface the `not_enabled`
case as a distinct error variant (so a caller knows to enable
the allocator types and retry rather than treating it as a
shape error).

### Public API

```text
// ----- entry points ------------------------------------------------

/// Parse ETF-encoded bytes (with the leading 131 version
/// prefix) of an `instrument:allocations/0,1` result term.
/// Same as decoding the bytes into a [`erly_etf::Term`] and
/// calling [`parse_allocations_term`]. Pure; never panics on
/// user input.
pub fn parse_allocations_bytes(bytes: &[u8])
    -> Result<Allocations, InstrumentError>;

/// Parse a pre-decoded [`erly_etf::Term`] of an
/// `instrument:allocations/0,1` result. Suitable for callers
/// that already drove `erly-etf` themselves.
pub fn parse_allocations_term(term: erly_etf::Term)
    -> Result<Allocations, InstrumentError>;

/// Parse ETF-encoded bytes of an `instrument:carriers/0,1`
/// result.
pub fn parse_carriers_bytes(bytes: &[u8])
    -> Result<Carriers, InstrumentError>;

/// Parse a pre-decoded [`erly_etf::Term`] of an
/// `instrument:carriers/0,1` result.
pub fn parse_carriers_term(term: erly_etf::Term)
    -> Result<Carriers, InstrumentError>;

// ----- allocations types ------------------------------------------

/// A parsed `instrument:allocations/0,1` result.
#[derive(Debug, Clone, PartialEq)]
pub struct Allocations {
    /// `HistogramStart` -- bytes; upper bound of histogram
    /// bucket 0. Defaults to 128 in OTP for `allocations/0`.
    histogram_start: u64,
    /// Bytes the BEAM allocator skipped to avoid harming
    /// system responsiveness during the scan. Zero when the
    /// scan was complete.
    unscanned_size: u64,
    /// One entry per origin (NIF / driver name, registered
    /// process name, mfa, pid, or port -- depending on the
    /// flags the caller passed to `allocations/1`).
    origins: Vec<OriginEntry>,
}

impl Allocations {
    pub fn histogram_start(&self) -> u64;
    pub fn unscanned_size(&self) -> u64;
    pub fn origins(&self) -> &[OriginEntry];
}

#[derive(Debug, Clone, PartialEq)]
pub struct OriginEntry {
    pub origin: AllocationOrigin,
    /// Per-block-type histograms for this origin. Order is
    /// the source map's iteration order.
    pub types: Vec<TypeHistogram>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeHistogram {
    /// Block type atom (`heap`, `binary`, `message`, etc.).
    /// Open set: new types appear in nearly every OTP minor
    /// release. Preserved as `Atom` rather than a closed enum.
    pub block_type: Atom,
    /// `histogram_width` non-negative bucket counts. Bucket 0
    /// holds blocks with size in `[0, histogram_start)`;
    /// bucket `i` (for `i >= 1`) holds blocks with size in
    /// `[histogram_start * 2^(i-1), histogram_start * 2^i)`,
    /// except the last bucket has no upper bound.
    pub buckets: Vec<u64>,
}

/// Origin of an allocation set. Default options to
/// `instrument:allocations/0,1` produce `Atom`-only origins;
/// `flags => [per_process | per_port | per_mfa]` produce the
/// other variants. Registered processes are substituted for
/// their registered name atom upstream.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AllocationOrigin {
    /// NIF / driver atom, registered-process name, or
    /// `'system'` when the scanner could not attribute the
    /// blocks to anything more specific.
    Named(Atom),
    /// `{Module, Function, Arity}` from `flags => [per_mfa]`.
    Mfa { module: Atom, function: Atom, arity: u32 },
    /// From `flags => [per_process]`. Note: registered pids are
    /// substituted upstream; this variant only carries
    /// unregistered pids.
    Pid(erly_symbols::Pid),
    /// From `flags => [per_port]`.
    Port(erly_symbols::Port),
}

// ----- carriers types ---------------------------------------------

/// A parsed `instrument:carriers/0,1` result.
#[derive(Debug, Clone, PartialEq)]
pub struct Carriers {
    /// `HistogramStart` for free-block histograms.
    /// Defaults to 512 in OTP for `carriers/0`.
    histogram_start: u64,
    /// Per-carrier summaries. Order is unspecified by OTP --
    /// the BIF flattens results from per-scheduler workers in
    /// receive-order.
    carriers: Vec<CarrierEntry>,
}

impl Carriers {
    pub fn histogram_start(&self) -> u64;
    pub fn carriers(&self) -> &[CarrierEntry];
}

#[derive(Debug, Clone, PartialEq)]
pub struct CarrierEntry {
    /// Owning allocator atom (`eheap_alloc`, `binary_alloc`,
    /// ...). Open set, preserved as `Atom`.
    pub allocator_type: Atom,
    /// Whether the carrier is in the migration pool.
    pub in_pool: bool,
    /// Total carrier size in bytes (including header).
    pub total_size: u64,
    /// Bytes skipped when the scan bailed out for
    /// responsiveness. Zero when fully scanned.
    pub unscanned_size: u64,
    /// Per-block-type aggregate `(count, total_bytes)` pairs.
    /// Empty when no blocks were attributed in this carrier.
    pub allocations: Vec<CarrierAllocation>,
    /// Free-block histogram rooted at
    /// `Carriers::histogram_start` (default 512). The
    /// carrier scan (`erl_alloc_util.c:8086-8089`) adds a
    /// `+1` offset after computing the slot index: bucket 0
    /// is always zero; bucket 1 covers
    /// `[0, histogram_start)`; bucket `i` (for `i >= 2`)
    /// covers `[histogram_start * 2^(i-2),
    /// histogram_start * 2^(i-1))`. Last bucket unbounded.
    pub free_blocks: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CarrierAllocation {
    pub block_type: Atom,
    pub count: u64,
    pub total_bytes: u64,
}

// ----- error type ------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum InstrumentError {
    /// ETF decode failed.
    Etf(#[from] erly_etf::DecodeError),
    /// Top-level shape did not match the `{ok, ...}` envelope.
    InvalidShape { detail: String },
    /// The BIF returned `{error, not_enabled}` -- the
    /// requested allocator types were not enabled when the
    /// scan ran. Caller should enable them and retry.
    NotEnabled,
    /// A field that should have been a non-negative integer
    /// fitting the destination type was missing, negative, or
    /// out of range.
    InvalidInteger { field: &'static str, detail: String },
    /// An origin tuple did not match the documented
    /// `mfa() | pid() | port()` shapes.
    InvalidOrigin { detail: String },
}
```

### Format details (precise)

**Allocations top-level shape.** `{ok, {HistStart, Unscanned,
Origins}}` per `instrument.erl:81-87`, where:
- `HistStart` -- positive integer (bytes); OTP enforces `>= 1`
  (`instrument.erl:379`).
- `Unscanned` -- non-negative integer (bytes; 0 when scan was
  complete).
- `Origins` -- a map from `allocation_origin()` to
  `#{Type :: atom() => block_histogram()}`.

The inner `block_histogram()` is an N-element tuple of
non-negative integers (`instrument.erl:64`). N is the
`histogram_width` from the request options (OTP defaults to
18 for allocations, 14 for carriers; max 32). The parser
preserves the source order and exposes both as `Vec<u64>`
since the arity is dynamic. An empty histogram tuple (arity
0) is valid OTP output: the C emitter uses
`ERTS_GLOBAL_LIT_EMPTY_TUPLE` when `hist_slot_count == 0`
(`erl_alloc_util.c:7828-7839`), representing "no blocks of
this type." The parser accepts arity 0 and exposes it as an
empty `Vec<u64>`.

**Histogram slot formula (OTP 27+).** This crate declares
`Peer-OTP: 27.0+`. The bucket-bound formulas throughout this
doc describe OTP 27+ behaviour, where
`get_hist_slot(v) = floor(log2(v)) + 1` for `v > 0`, and 0
for `v == 0` (`erl_alloc_util.c:7567-7591`). OTP 26 used
`u64_log2(v + 1)` (`erl_alloc_util.c:7612-7615` at the
OTP-26.0 tag), which produces different slot assignments and
therefore different bucket boundaries (OTP-26 boundaries would
be 1, 3, 7, 15, ... rather than 1, 2, 4, 8, ...). Callers
reading OTP-26-generated `instrument` snapshots would see
different bucket boundaries and should not use the formulas
here. OTP 26 support is deferred in
`docs/process/otp-pin-bump.md`.

**Allocations origin shape.** `allocation_origin() =
atom() | mfa() | pid() | port()`
(`instrument.erl:87`). With default options (no `per_process` /
`per_port` / `per_mfa` flags) on OTP 28, only atoms appear --
the variant union is for the flagged forms. Registered pids
are replaced by their registered name atom by
`alloc_hist_registered/1` (`instrument.erl:214-226`) before
the term is built, so a `Pid` variant only carries
unregistered pids.

**Carriers top-level shape.** `{ok, {HistStart, Carriers}}`
per `instrument.erl:274-283`, where each carrier is a
6-tuple:
1. `AllocatorType :: atom()` -- allocator name.
2. `InPool :: boolean()` -- migration-pool membership.
3. `TotalSize :: non_neg_integer()` -- bytes.
4. `UnscannedSize :: non_neg_integer()` -- bytes.
5. `Allocations :: [{atom(), non_neg_integer(),
   non_neg_integer()}]` -- list of `(type, count, size)`
   3-tuples; empty when no blocks attributed.
6. `FreeBlocks :: block_histogram()` -- free-block-size
   tuple of `histogram_width` buckets.

**Numeric ranges.** All sizes / counts are `UWord` in C
(`u64` on 64-bit hosts). On the wire they arrive as
SMALL_INTEGER_EXT for small values and LARGE_INTEGER_EXT for
larger. The parser accepts either via `term_to_u64` and
rejects negative or out-of-range values as
`InvalidInteger`.

**Error envelope.** Both BIFs can return `{error,
not_enabled}` when the requested allocator types are not
running. The parser surfaces this as
`InstrumentError::NotEnabled` rather than
`InvalidShape`, since it is an expected operational
condition the caller acts on by enabling allocators and
retrying.

## Out of scope

### Out of domain

- **`instrument` runtime control.** `instrument:allocations/1`
  and `carriers/1` are run in-process by a live BEAM; this
  crate is read-only post-mortem. Triggering and collection
  belong to `erly-instrument-blocking` (live-node, ready;
  pairs with this crate).
- **Cross-snapshot diffing.** Computing a delta between two
  `instrument` captures (per-origin allocation drift, carrier
  growth, free-block fragmentation change) is an analysis
  layer on top of decoded values, not decoding. Belongs in a
  future focused `erly-instrument-diff` view-crate (the same
  split as `erly-msacc`'s diff entry); the decoder surface is
  complete without it.
- **Pretty-printing.** OTP's example `instrument(3)` output
  is presentation work; callers render their own tables /
  flame graphs.
- **Histogram bucket bounds as concrete byte ranges.** The
  parser exposes `histogram_start` and the bucket vector;
  computing the `[histogram_start * 2^(i-1), histogram_start
  * 2^i)` range per bucket (i >= 1; bucket 0 is
  `[0, histogram_start)`) is a one-liner the caller writes
  once for their presentation. Adding it to the typed surface
  would impose a presentation choice (open vs closed last
  bucket) on every caller.
- **Salsa, async.** ADR 0002 / 0003.
- **Logging.** Foundation crates return data; they do not
  log.

### Deferred (with engineering reason)

- **Criterion benchmarks.** Per the deferred-benchmark
  pattern. *Engineering reason:* parse cost is dominated by
  ETF decode of small terms; sibling profiler crates establish
  the workload-described budget.

## Definition of done for v0.1

- `parse_allocations_bytes`, `parse_allocations_term`,
  `parse_carriers_bytes`, `parse_carriers_term`,
  `Allocations`, `OriginEntry`, `TypeHistogram`,
  `AllocationOrigin`, `Carriers`, `CarrierEntry`,
  `CarrierAllocation`, `InstrumentError` implemented as
  documented.
- Re-exports: `DecodeError`, `Term` (from `erly-etf`); `Atom`,
  `Pid`, `Port` (from `erly-symbols`).
- Real-fixture corpus committed under
  `crates/erly-instrument/tests/fixtures/`:
  - **allocations-default/**: ETF bytes of
    `instrument:allocations(#{histogram_width => 18})`.
  - **allocations-narrow/**: narrower histogram width to
    exercise non-default arity.
  - **carriers-default/**: ETF bytes of
    `instrument:carriers(#{histogram_width => 14})`.
- Differential oracle (ADR 0008) at
  `crates/erly-instrument/tests/fixtures/instrument_oracle.toml`,
  generated by `cargo xtask gen-instrument-oracle` driving
  `crates/xtask/oracles/instrument/probe.erl`. The probe
  decodes each fixture's ETF bytes via OTP's
  `binary_to_term/1` and emits a TOML reduction. Per fixture:
  `kind` (allocations|carriers), `histogram_start`,
  `histogram_width` (allocations: bucket-vector length of any
  origin-type; carriers: free-blocks vector length),
  `origin_atom_count` / `carrier_count`, sorted set of
  `block_type` atoms encountered, sorted set of `allocator_type`
  atoms (carriers only), `unscanned_seen` flag.
- Per-error-variant unit tests using hand-built
  `erly_etf::Term` values: `NotEnabled`, `InvalidShape`
  (multiple branches), `InvalidInteger`, `InvalidOrigin`.
- Property test (proptest): `parse_allocations_bytes` and
  `parse_carriers_bytes` never panic on arbitrary bytes.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
- xtask subcommands `gen-instrument-fixtures`,
  `gen-instrument-oracle` with usage strings.
- All five gates green.
- Scope-doc Status set to `ready` and the per-crate
  at-a-glance row in `02-roadmap.md` updated.

## Trust model

Same as the other profiler crates: user-supplied ETF bytes
from the user's own `instrument` recording. Same-access
caveat. ETF decode errors map to `InstrumentError::Etf`
without panicking.

## Performance budget

Workload: post-mortem inspection of an `instrument`
snapshot. Typical sizes range from a few KB on a small
single-scheduler system to ~1MB for a many-core box scanned
across all 10 alloc-util allocators. Budget: linear in input
bytes; memory is O(origins * types) for allocations and
O(carriers) for carriers. "Don't be embarrassing": a 1MB ETF
blob parses in under 50ms on a modern host. Cold path;
benchmarks deferred.

## Test strategy

- **Unit tests** (`tests/unit.rs`, 34 standalone tests + 1
  `proptest!` block containing 2 proptests, 36 total): per-error-variant tests using hand-built
  `erly_etf::Term` values; `NotEnabled` envelope recognition;
  mfa-origin / pid-origin / port-origin shape decoding;
  empty-list carrier `allocations` field acceptance;
  histogram-arity preservation.
- **Real fixtures.** Three committed ETF blobs generated
  by the probe against the pinned OTP toolchain.
- **Differential oracle** (`tests/oracle.rs`, 1 test): per
  ADR 0008. Probe decodes ETF via `binary_to_term/1` and
  emits the same comparison shape as the parser produces,
  asserting histogram-start, width, origin/carrier counts,
  sorted block-type atom sets, and `unscanned_seen` flag
  against three committed ETF fixtures.
- **Property tests.** `proptest` (in `tests/unit.rs`):
  arbitrary bytes never panic for either entry point.

## Runtime stance

Layer 3 composition crate. `parse_*_bytes` is sans-io;
`parse_*_term` is pure. No tokio, no async-std, no salsa.
Std-only at the public surface plus `erly-etf`,
`erly-symbols`, `thiserror`. `#![forbid(unsafe_code)]`.

## Open questions

1. **Block-type atom forward compatibility.** New block-type
   atoms ship in nearly every OTP minor release
   (`code_coverage` in OTP 27, `paused_timer` and
   `errno_map`/`errno_entry`/`errno_table`/`errno_table_buckets`
   in OTP 28, etc.). The parser preserves them as `Atom` rather
   than a closed enum; this is the right call (closed enum
   would force a breaking release per OTP minor) but means
   callers iterating known types build their own mapping.
   Documented; revisit if a strict-typed caller surfaces.
2. **Origin variant union.** Default `instrument:allocations/0`
   options (no flags) only produce atom origins. The
   `Mfa`/`Pid`/`Port` variants exist for `flags =>
   [per_mfa | per_process | per_port]` callers and are
   exercised by hand-built unit-test terms rather than real
   fixtures (the default fixtures stay simple). Consider
   adding a flagged-allocations fixture if a tool builder
   reports the variants worth oracle-pinning.

## Notes on design choices

- **Two parser entry points instead of a single tagged
  result.** `instrument:allocations/0,1` and
  `instrument:carriers/0,1` are operationally distinct BIFs
  with distinct outputs; folding both into a single
  `InstrumentResult { Allocations(_), Carriers(_) }` would
  force a runtime tag-check on callers that already know
  which BIF produced their bytes. Two parsers keep the
  surface honest.
- **`Vec<u64>` for histogram buckets.** `histogram_width` is
  caller-controlled (1..=32) and varies per fixture, so a
  fixed-size array is wrong. `Vec<u64>` matches the source
  arity verbatim.
- **`AllocationOrigin::Named` carries `Atom`, not a closed
  enum.** Origin atoms include user NIF / driver names that
  are not knowable at compile time; prior-art analysers that
  took a closed-enum approach for similar open atom sets got
  the design wrong.
- **`NotEnabled` as a distinct error variant.**
  `{error, not_enabled}` is documented and operationally
  expected (the caller flips
  `+Mim` / `system_flag(allocator_types_enabled, _)` and
  retries). Folding it into `InvalidShape` would force the
  caller to string-match the detail field.
- **`detail` strings describe the offending term, not dump it.**
  Every shape-mismatch `detail` renders the unexpected term via
  `erly_etf::describe_term`, so a mismatch reports `map(3)` or
  `tuple/6` rather than the `Debug` rendering of a subtree that,
  on a real `instrument:carriers/1` reply, can run to megabytes.
  Shape checks likewise delegate to the canonical `erly-etf`
  helpers (`expect_atom`, `expect_bool`,
  `expect_nonneg_integer`) rather than re-implementing the match
  ladders. The ownership-taking helpers (`unwrap_2_tuple`,
  `unwrap_3_tuple`, `list_elements`) stay local: they
  `std::mem::take` the elements out of the term, which the
  borrowing `expect_tuple_ref` / `expect_list_ref` cannot do
  without a deep copy.
