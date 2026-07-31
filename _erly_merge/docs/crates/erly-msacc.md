# erly-msacc

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `erly-etf` and
`erly-symbols`)

## What this crate is

A read-only decoder for the structured terms returned by
`msacc:stats/0` (wrapped raw form) and `msacc:stats/2`
(percentage form). msacc is OTP's microstate-
accounting profiler: a built-in BEAM facility that counts
microseconds each scheduler / async / poll / aux thread spends
in named states (alloc, gc, sleep, port, ...). Like cprof, it
returns its result in-process as an Erlang term -- there is no
on-disk file format. To consume it post-mortem, callers
serialise the term via `term_to_binary/1` and persist the bytes;
this crate decodes those bytes (or any equivalent ETF-encoded
term, or a pre-decoded `erly_etf::Term`) into typed
[`MsaccData`] values.

This is the fourth profiler-format crate, completing the
eprof / fprof / cprof / msacc family. Forcing function:
callers building thread-state regression detectors,
scheduler-pressure dashboards, or per-state busy-wait audits
want to read archived msacc outputs without re-running msacc or
driving an Erlang shell.

References:
`~/github/erlang/otp/lib/runtime_tools/src/msacc.erl` (lines
98-140 are the canonical type definitions: `msacc_data`,
`msacc_data_thread`, `msacc_data_counters`, `msacc_stats`,
`msacc_stats_thread`, `msacc_stats_counters`, `msacc_type`,
`msacc_id`, `msacc_state`).

Oracle posture follows ADR 0008. The differential oracle pins
the parser's output for a curated set of fixtures. The probe
escript drives msacc against deterministic workloads, captures
`term_to_binary(Result)` bytes, decodes them via OTP's
`binary_to_term/1`, and emits a TOML reduction the parser is
collapsed against. Counter values are microseconds-since-reset;
for a fixed workload they are not bit-stable across runs, so the
oracle compares *shape* (thread count by type, state-key set,
all-counters-non-negative) rather than absolute counter values.
The oracle
exercises the 7 non-extended states only (`aux`, `check_io`,
`emulator`, `gc`, `other`, `port`, `sleep`), because the
mise.toml-pinned standard OTP build is compiled with
`ERTS_ENABLE_MSACC=1` (7-state); the 8 extended states
(`alloc`, `bif`, `busy_wait`, `ets`, `gc_full`, `nif`, `send`,
`timers`) require a custom `ERTS_ENABLE_MSACC=2` build and are
validated via constructed Terms in the exhaustive mapping test
`all_15_state_wire_atoms_decode_to_expected_variants`.

## Scope

Two surfaces: an ETF-bytes parser and a pre-decoded
`erly_etf::Term` parser. Both forms (`msacc_data` and
`msacc_stats`) are accepted; the parser disambiguates on the
`'$type'` map key.

### Public API

```text
// ----- entry points ------------------------------------------------

/// Return true if bytes look like ETF-encoded msacc output.
/// Checks: 0x83 version byte, LIST_EXT (108) or NIL_EXT (106) outer.
/// For LIST_EXT: also checks that bytes[6] == MAP_EXT (116),
/// confirming the "list of thread maps" shape. NIL_EXT (empty list)
/// probes true directly. Mutual exclusion vs erly-cprof and
/// erly-boot-script (both SMALL_TUPLE_EXT outer). Per ADR 0018.
/// Never panics.
pub fn probe(bytes: &[u8]) -> bool;

/// Parse ETF-encoded bytes (with the 131 version prefix) of an
/// msacc result term. Same as decoding the bytes into a
/// [`erly_etf::Term`] and calling [`parse_term`]. Pure;
/// never panics on user input.
pub fn parse_bytes(bytes: &[u8]) -> Result<MsaccData, MsaccError>;

/// Parse a pre-decoded [`erly_etf::Term`]. Suitable for callers
/// who already drove `erly-etf` themselves.
pub fn parse_term(term: erly_etf::Term) -> Result<MsaccData, MsaccError>;

// ----- types -------------------------------------------------------

/// A parsed msacc result.
///
/// One [`MsaccThread`] per thread the runtime accounted for.
/// Order follows the source term (which is the order
/// `erlang:statistics/1` returned).
#[derive(Debug, Clone, PartialEq)]
pub struct MsaccData {
    /// Form of the data: raw counters or percentage stats.
    kind: MsaccKind,
    /// One entry per thread.
    threads: Vec<MsaccThread>,
}

impl MsaccData {
    pub fn kind(&self) -> MsaccKind;
    pub fn threads(&self) -> &[MsaccThread];
    /// Programmatic constructor for downstream simulators / test
    /// harnesses. For parsed data use `parse_bytes` / `parse_term`.
    pub fn new(kind: MsaccKind, threads: Vec<MsaccThread>) -> Self;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MsaccKind {
    /// Raw `erlang:statistics(microstate_accounting)` form;
    /// counters are microseconds.
    Data,
    /// Computed `msacc:stats/0,2` form; counters are
    /// percentages with a per-thread system field.
    Stats,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MsaccThread {
    pub thread_type: MsaccThreadType,
    /// `None` for type-merged entries (msacc:stats(type, Data));
    /// `Some` for all per-thread entries.
    pub id: Option<u32>,
    /// Present only when `kind == Stats`. The per-thread system
    /// percentage, computed by `msacc:stats/2`.
    pub system_percent: Option<f64>,
    /// Per-state counters. The value type carries either raw
    /// microseconds (`Data` kind) or the `(thread, system)`
    /// percentage pair (`Stats` kind).
    pub counters: Vec<(MsaccState, MsaccCounter)>,
}

/// Thread categories per `msacc:msacc_type/0` (lib/runtime_tools/
/// src/msacc.erl line 130).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MsaccThreadType {
    Aux,
    Async,
    DirtyCpuScheduler,
    DirtyIoScheduler,
    Poll,
    Scheduler,
}

/// Microstate per `msacc:msacc_state/0` (lib/runtime_tools/
/// src/msacc.erl line 138). Closed enum pinned to the OTP 28
/// 15-state catalogue. An unknown wire atom returns
/// `MsaccError::InvalidShape`; it is not silently preserved.
/// When OTP adds a state, bump `mise.toml`, regenerate oracles,
/// and add the variant.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MsaccState {
    Alloc,
    Aux,
    Bif,
    BusyWait,
    CheckIo,
    Emulator,
    Ets,
    Gc,
    /// Wire atom is `"gc_full"` (erl_msacc.h:119); the Erlang
    /// type spec says `gc_fullsweep` -- a doc-layer artifact.
    GcFullsweep,
    Nif,
    /// Time the runtime could not classify into another state.
    Other,
    Port,
    Send,
    Sleep,
    Timers,
}

/// One counter cell. Type depends on which msacc form produced
/// the term and whether OTP was compiled with
/// `ERTS_MSACC_STATE_COUNTERS` (erl_msacc.c:190-194).
#[derive(Debug, Clone, PartialEq)]
pub enum MsaccCounter {
    /// Raw microseconds, from `erlang:statistics(microstate_accounting)`.
    Microseconds(u64),
    /// `(thread_percent, system_percent)` from `msacc:stats/2`.
    Percent { thread: f64, system: f64 },
    /// Raw microseconds plus a state-transition count, produced when
    /// OTP is compiled with `ERTS_MSACC_STATE_COUNTERS` defined
    /// (`erl_msacc.c:190-194`). The ERTS C layer emits a
    /// `{PerfCount, StateCount}` 2-tuple; `msacc:stats/0` converts
    /// `PerfCount` to microseconds via
    /// `erlang:convert_time_unit(PerfCount, perf_counter, 1000000)`
    /// before re-wrapping (`msacc.erl:308-312`).
    MicrosecondsWithCount { us: u64, count: u64 },
    /// Percentage pair plus a hardware counter, produced when OTP is
    /// compiled with `ERTS_MSACC_STATE_COUNTERS` and the stats form
    /// is used. The `cnt` key is added to the stats counter map.
    PercentWithCount { thread: f64, system: f64, count: u64 },
}

// ----- error type --------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum MsaccError {
    #[error("ETF decode failed: {0}")]
    Etf(erly_etf::DecodeError),

    #[error("invalid msacc shape: {detail}")]
    InvalidShape { detail: String },

    #[error("invalid integer in {field}: {detail}")]
    InvalidInteger { field: &'static str, detail: String },

    #[error("invalid float in {field}: {detail}")]
    InvalidFloat { field: &'static str, detail: String },
}
```

### Format details (precise)

**Top-level shape.** A proper list of maps. Each map carries:

- `'$type'`: atom `msacc_data` or `msacc_stats`. **Required;**
  `erlang:statistics(microstate_accounting)` (the lower-level
  BIF) does *not* emit this key -- `msacc:stats/0` adds it when
  wrapping the raw BIF result (`msacc.erl:317`). Callers
  serialising for this crate must go through `msacc:stats/0,2`
  to get the canonical wrapped form. Determines
  the counter shape across the rest of the map.
- `type`: atom -- one of `aux`, `async`, `dirty_cpu_scheduler`,
  `dirty_io_scheduler`, `poll`, `scheduler`.
- `id`: non-negative integer (thread / scheduler ID). **Optional**:
  absent when data was produced via `msacc:stats(type, Data)`, which
  aggregates threads by type and strips `id` (`maps:remove(id, M0)` at
  `msacc.erl:443,469`). The documented call path
  `msacc:print(msacc:stats(type, msacc:stats()))` at `msacc.erl:244-246`
  produces type-merged output. `MsaccThread.id` is `Option<u32>`:
  `None` for type-merged entries, `Some(n)` for per-thread entries.
- `counters`: map of state-atom to counter-value. State atoms
  are drawn from the OTP 28 catalogue (15 entries); an unknown
  atom returns `MsaccError::InvalidShape`. When OTP adds a state,
  bump `mise.toml`, regenerate oracles, and add the variant.
- `system` (only when `'$type'` is `msacc_stats`): float. The
  per-thread system percentage. A `msacc_data` thread map carrying
  `system` returns `MsaccError::InvalidShape`: OTP only grows the
  key in `get_thread_perc/2` (`msacc.erl` lines 421-426), which
  rewrites `'$type'` to `msacc_stats` in the same map update, so the
  combination is a shape OTP cannot emit.

An unknown thread-map key returns `MsaccError::InvalidShape`,
matching the counters-map behaviour. The key set is closed at the
C level: `erts_msacc_gather_stats` in
`erts/emulator/beam/erl_msacc.c` builds a fixed three-key flatmap
(`counters`, `id`, `type`; `map->size = 3`), and `msacc.erl` adds
only `'$type'` and, for the percentage form, `system`. The
`msacc_data_thread()` / `msacc_stats_thread()` type specs have
carried the same keys unchanged across every OTP release in the
supported peer range.

All threads in the list must share the same `'$type'`; a list
mixing `msacc_data` and `msacc_stats` threads is rejected as
`MsaccError::InvalidShape` since OTP never produces such a list.

**Counter shape (`msacc_data`).** Each `counters` value is a
non-negative integer (microseconds). Values may exceed
`u32::MAX` over a long-running workload; we use `u64`.

**Counter shape (`msacc_stats`).** Each `counters` value is a
2-key map `#{thread => float, system => float}`. Floats may
fall slightly outside `[0.0, 100.0]` due to rounding; the
parser does not range-check them.

## Out of scope

### Out of domain

- **msacc runtime control.** `msacc:start/0,1`, `msacc:stop/0`,
  `msacc:reset/0`, `erlang:system_flag(microstate_accounting, _)`.
  Read-only crate; control belongs to `erly-msacc-blocking` (phase
  9.5).
- **Pretty-printing.** msacc's own `print/1,2,3` produces a
  tabular representation; that is presentation work and lives
  at the caller.
- **`msacc:stats/2` analysis transformations**
  (`system_realtime`, `system_runtime`, `realtime`, `runtime`,
  `type`). These are pure functions over `msacc_data()` terms
  (percentage calculation, merge-by-type), not a wire format
  or decode concern. A caller with a parsed `MsaccData` can
  compute them client-side from the typed counters.
- **`msacc:to_file/1` text format.** msacc's text dump uses
  `io_lib:format("~p.~n", ...)` and `file:consult/1` for
  read-back. Decoding requires a general Erlang term-text
  parser, which is a separate crate's responsibility (not an
  ETF decoder concern). ETF is the dominant carry-on-wire
  shape for msacc data; callers who persisted via `to_file/1`
  can re-read it via `file:consult/1` on the BEAM side and
  re-serialise through `term_to_binary/1`.
- **Salsa, async.** ADR 0002 / 0003.
- **Logging.** Foundation crates return data; they do not log.

### Deferred (with engineering reason)

- **Cross-msacc-snapshot diffing.** Computing a delta between
  two msacc captures (per-state delta-microseconds, per-thread
  busy-wait drift). *Speculative ergonomics:* the typed
  `MsaccData` surface is complete; diffing is analysis sugar
  layered on it. A focused `erly-msacc-diff` view-crate is the
  right shape if multiple callers converge on shared diff
  semantics (paired-by-id vs aggregated-across-types).
- **Criterion benchmarks.** Per the deferred-benchmark pattern.
  *Engineering reason:* parse cost is dominated by ETF decode
  of small terms; sibling profiler crates establish the
  workload-described budget.
- **Extended-state (15-state) differential oracle.** *Engineering
  reason:* extended msacc states require a custom
  `ERTS_ENABLE_MSACC=2` OTP build, which is outside the
  mise.toml-pinned standard toolchain (`ERTS_ENABLE_MSACC=1`,
  7-state); a custom-build fixture would also break
  `gen-msacc-oracle` reproducibility against the pin. Atom
  spellings are pinned to `erl_msacc.h` via the exhaustive
  mapping test, so the fidelity risk is covered. *Unblock
  trigger:* a custom-OTP fixture-generation path.
- **`ERTS_MSACC_STATE_COUNTERS` differential oracle.** When OTP is
  compiled with `ERTS_MSACC_STATE_COUNTERS` defined
  (`erl_msacc.c:190-194`), each Data counter becomes a
  `{PerfCount, StateCount}` 2-tuple and each Stats counter gains a
  `cnt` key (`msacc.erl:427-434`).  The parser handles both shapes
  (producing `MsaccCounter::MicrosecondsWithCount` and
  `MsaccCounter::PercentWithCount`), validated via constructed-input
  unit tests.  *Engineering reason:* a differential oracle fixture
  requires a custom OTP build (separate from the
  `ERTS_ENABLE_MSACC=2` gate); same unblock trigger: a
  custom-OTP fixture-generation path that can target both compile
  flags together.

## Definition of done for v0.1

- Re-exports: `DecodeError`, `Term` (from `erly-etf`).
- `parse_bytes`, `parse_term`, `MsaccData`, `MsaccThread`,
  `MsaccKind`, `MsaccThreadType`, `MsaccState`, `MsaccCounter`,
  `MsaccError` implemented as documented.
- Real-fixture corpus committed under
  `crates/erly-msacc/tests/fixtures/`:
  - **typical-data/**: ETF bytes of
    `erlang:statistics(microstate_accounting)` after a
    deterministic workload exercising each scheduler.
  - **typical-stats/**: ETF bytes of
    `msacc:stats(realtime, msacc:stats())` for the same
    workload.
- Differential oracle (ADR 0008) at
  `crates/erly-msacc/tests/fixtures/msacc_oracle.toml`,
  generated by `cargo xtask gen-msacc-oracle` driving
  `crates/xtask/oracles/msacc/probe.erl`. The probe decodes
  each fixture's ETF bytes via OTP's `binary_to_term/1` and
  emits a TOML reduction: per-fixture `kind`, `thread_count`,
  thread-type histogram, and state-key set. The oracle compares
  structural shape only -- counter values drift across runs and
  are not asserted.
- Per-error-variant unit tests using hand-built
  `erly_etf::Term` values.
- Property test (proptest): `parse_bytes` never panics on
  arbitrary bytes.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
- xtask subcommands `gen-msacc-fixtures`, `gen-msacc-oracle`
  with usage strings.
- All five gates green.
- Scope-doc Status set to `ready` and the per-crate at-a-
  glance row in `02-roadmap.md` updated.

## Trust model

Same as the other profiler crates: user-supplied ETF bytes from
the user's own msacc recording. Same-access caveat. ETF decode
errors map to `MsaccError::Etf` without panicking.

## Performance budget

Workload: post-mortem inspection of an msacc snapshot. Typical
sizes range from a few KB (small system, single-scheduler) to
~50KB (multi-core box). Budget: linear in input bytes; memory
is O(threads * states) which is bounded by the runtime's
thread count times 15 states. "Don't be embarrassing": a 50KB
ETF blob parses in under 10ms on a modern host. Cold path;
benchmarks deferred.

## Test strategy

- **Unit tests.** Per-error-variant tests using hand-built
  `erly_etf::Term` values; per-shape tests for `Data` vs
  `Stats`; mixed-shape rejection; unknown-state rejection
  (closed-enum discipline).
- **Real fixtures.** Two committed ETF blobs generated by
  `oracles/msacc/probe.erl` against the pinned OTP toolchain
  (two-step `gen-msacc-fixtures` / `gen-msacc-oracle`).
- **Differential oracle.** Per ADR 0008. Probe decodes ETF via
  `binary_to_term/1` and emits the same comparison shape as
  the parser produces.
- **Property tests.** `proptest`: arbitrary bytes never panic
  for `parse_bytes`.

## Runtime stance

Layer 3 composition crate. `parse_bytes` is sans-io;
`parse_term` is pure. No tokio, no async-std, no salsa. Std-
only at the public surface plus `erly-etf`, `erly-symbols`,
`thiserror`. `#![forbid(unsafe_code)]`.

Serde is opt-in via the `serde` feature per ADR 0014. The feature
is off by default and pulls in the matching feature on
`erly-symbols`. The msacc types themselves derive serde directly
-- their only invariant is structural shape (any combination of
fields the parser can produce is valid). `MsaccError` is
intentionally **not** serde-derived -- errors are returned at the
call site, not persisted.

## Open questions

1. **State-name forward compatibility (resolved).** `MsaccState`
   is now a closed enum pinned to the OTP 28 catalogue. Unknown
   wire atoms return `MsaccError::InvalidShape` rather than being
   silently wrapped in `Unknown(Atom)`. When OTP adds a state,
   bump `mise.toml`, regenerate oracles, add the variant.
2. **Heterogeneous-list rejection.** Mixing `msacc_data` and
   `msacc_stats` threads in one list is rejected. OTP itself
   never produces such a list; the rejection is a sanity gate,
   not a permissive forward-compat path.
3. **MSACC-008 resolved: Stats form is live in OTP 28.** Investigated
   against `msacc.erl`. `msacc:stats/0` (lines 306-319) returns raw
   `msacc_data`; `msacc:stats(realtime, Stats)` and
   `msacc:stats(runtime, Stats)` (lines 354-360) call
   `get_thread_perc/2` (lines 421-434) which converts each `msacc_data`
   thread map into an `msacc_stats` thread map with percentage counters.
   The documented `msacc:print(msacc:stats(realtime, msacc:stats()))`
   call path (line 239) produces the Stats form. The parser's Stats-form
   branch is correct and reachable. No code change needed.

## Notes on design choices

- **Separate enum variants for Data vs Stats counter values.**
  The two forms share metadata but differ in counter shape;
  forcing a single counter type would either lose precision
  (truncating microseconds to f64) or lose semantics (wrapping
  percentages in a microseconds-shaped field). The
  `MsaccCounter` enum keeps the shapes honest.
- **`Vec<(MsaccState, MsaccCounter)>` rather than HashMap.**
  Order from the source term is preserved. A caller that
  needs constant-time lookup builds a HashMap themselves.
- **`u64` for microseconds.** `non_neg_integer()` has no upper
  bound in Erlang; `u64` accommodates a thread that has been
  in one state for >584 millennia. Practical headroom.
- **`f64` for percentages.** OTP's float representation is
  64-bit IEEE 754 throughout; matching here avoids precision
  loss on round-trip.
