# erly-cprof

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `erly-etf` and
`erly-symbols`)

## What this crate is

A read-only decoder for the structured term that OTP's
`cprof:analyse/0,1,2` returns. cprof is OTP's call-count
profiler. Unlike `eprof` (text file via `eprof:log/1`) and
`fprof` (binary trace file via `dbg`'s tracer), cprof returns
its result in-process as an Erlang term -- there is no file
format. To consume it post-mortem, callers serialise the term
via `term_to_binary/1` and persist the bytes; this crate
decodes those bytes (or any equivalent ETF-encoded term, or a
pre-decoded `erly_etf::Term`) into typed
`CprofAnalysis` values.

This is the third profiler-format crate, completing the
eprof / fprof / cprof trio. Forcing function: callers
building call-count regression detectors, hot-function
auditors, or per-module-per-function dashboards want to read
archived cprof outputs without re-running cprof or driving an
Erlang shell.

References:
`~/github/erlang/otp/lib/tools/src/cprof.erl` (`analyse/0,1,2`
at lines 306-396 -- the canonical return shape; the
`mod_analysis_list()` / `mod_analysis()` / `func_analysis_list()`
type definitions at lines 300-304 are the public contract).

Oracle posture follows ADR 0008. The differential oracle pins
the parser's output for a curated set of fixtures. The probe
escript runs cprof against a deterministic workload, captures
`term_to_binary(cprof:analyse(0))` bytes (`Limit=0` to keep
all functions), and emits a TOML reduction of the same shape
the parser produces. Comparison is exact-equal on the integer
counts, which are deterministic for a fixed workload.

## Scope

Two surfaces: an ETF-bytes parser and a pre-decoded
`erly_etf::Term` parser.

### Public API

```text
// ----- entry points ------------------------------------------------

/// Return true if bytes look like ETF-encoded cprof:analyse output.
/// Checks: 0x83 version byte, SMALL_TUPLE_EXT (104) outer, arity 2
/// or 3. Arity-2: first element is an integer tag. Arity-3: first
/// element is an atom (any encoding), second element is an integer.
/// Mutual exclusion vs erly-msacc (LIST_EXT outer) and
/// erly-boot-script (3-tuple, second element is a tuple not int).
/// Per ADR 0018. Never panics.
pub fn probe(bytes: &[u8]) -> bool;

/// Parse ETF-encoded bytes (with the 131 version prefix) of a
/// `cprof:analyse/0`, `cprof:analyse/1`, or `cprof:analyse/2`
/// return term. Same as decoding the bytes into a
/// [`erly_etf::Term`] and calling [`parse_term`]. Pure; never
/// panics on user input.
pub fn parse_bytes(bytes: &[u8])
    -> Result<CprofAnalysis, CprofError>;

/// Parse a pre-decoded [`erly_etf::Term`]. Suitable for callers
/// who already drove `erly-etf` themselves (e.g. inside a salsa
/// query graph that decodes once and feeds the term to multiple
/// callers).
pub fn parse_term(term: erly_etf::Term)
    -> Result<CprofAnalysis, CprofError>;

// ----- re-exports ---------------------------------------------------

// The term and identity types carried by public fields, variants, and
// parameters, so callers need no direct `erly-etf` / `erly-symbols` dep.
pub use erly_etf::{DecodeError, Term};
pub use erly_symbols::{Atom, Mfa};

// ----- types -------------------------------------------------------

/// A parsed cprof analysis result.
///
/// Maps to the aggregate `analyse/0` / `analyse(Limit)` return shape:
/// `{AllCallCount, [{Mod, ModCallCount, [{MFA, Count}, ...]}, ...]}`.
///
/// `analyse(Mod)` and `analyse(Mod, Limit)` return a
/// `{Mod, ModCallCount, FuncList}` tuple instead. The parser
/// accepts both: the 3-tuple form lifts to a single-module
/// analysis with `total_call_count == ModCallCount`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CprofAnalysis {
    /// `AllCallCount` from the aggregate form, the sum of `ModCallCount`
    /// across every entry in `modules`.
    total_call_count: u64,
    /// One entry per module that had any call-count data.
    /// Order matches the source term (cprof returns modules
    /// sorted by descending call count).
    modules: Vec<CprofModule>,
}

impl CprofAnalysis {
    pub fn total_call_count(&self) -> u64;
    pub fn modules(&self) -> &[CprofModule];
    /// Programmatic constructor for downstream simulators / test
    /// harnesses. For parsed data use `parse_bytes` / `parse_term`.
    pub fn new(total_call_count: u64, modules: Vec<CprofModule>) -> Self;
}

/// One module's call-count entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CprofModule {
    /// Module name as the source term carried it.
    pub module: Atom,
    /// Sum of call counts across every function defined in the
    /// module, including those filtered out by `Limit`. May be
    /// strictly greater than the sum of `func.call_count` when
    /// `analyse/_, Limit > 1` was used.
    pub mod_call_count: u64,
    /// Per-function entries that survived the `Limit` filter.
    /// Order matches the source term (descending call count).
    pub functions: Vec<CprofFunction>,
}

impl CprofModule {
    /// Calls attributed to functions filtered out by
    /// `cprof:analyse(_, Limit)`. Computed as
    /// `mod_call_count - sum(functions[*].call_count)`. Returns `0`
    /// when no filtering occurred (i.e. when `Limit = 0` or all
    /// functions survived). Uses `saturating_sub` to defend against
    /// fabricated `CprofAnalysis::new()` data where the OTP
    /// invariant `mod_call_count >= sum(functions)` might not hold.
    pub fn hidden_call_count(&self) -> u64;
}

/// One function's call-count entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CprofFunction {
    /// MFA in arity form. cprof always supplies arity (it
    /// instruments at the BEAM-function level via call-count
    /// breakpoints).
    pub mfa: erly_symbols::Mfa,
    /// Number of times this function was called while the
    /// counter was active.
    pub call_count: u64,
}

// MFA values are the canonical `erly_symbols::Mfa` per ADR 0019
// (the `CprofMfa` alias was removed, symmetric to `FprofMfa`).
// `Display` formats as `module:function/arity` with Erlang-convention
// atom quoting. Derives on the canonical type: Debug, Clone,
// PartialEq, Eq, Hash, PartialOrd, Ord.

// ----- error type --------------------------------------------------

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CprofError {
    /// ETF decode failed.
    #[error("ETF decode failed: {0}")]
    Etf(erly_etf::DecodeError),

    /// The top-level term shape was not a recognised cprof
    /// `analyse` return.
    #[error("invalid cprof analyse shape: {detail}")]
    InvalidShape { detail: String },

    /// A field that should have been a non-negative integer was
    /// out of range or carried the wrong term shape.
    #[error("invalid call count in `{field}`: {detail}")]
    InvalidCount {
        field: &'static str,
        detail: String,
    },

    /// An MFA tuple did not have the expected
    /// `{atom, atom, integer}` shape.
    #[error("invalid MFA: {detail}")]
    InvalidMfa { detail: String },
}
```

### Format details (precise)

**Aggregate 2-tuple shape.** Per `cprof.erl:306-338`, produced by
`analyse/0` and by `analyse/1` when the argument is a non-negative
integer limit:

```erlang
{AllCallCount :: non_neg_integer(),
 [{Mod :: atom(),
   ModCallCount :: non_neg_integer(),
   [{ {Mod, FunName :: atom(), Arity :: non_neg_integer()},
      FuncCallCount :: non_neg_integer()
    },
    ...
   ]
  },
  ...
 ]
}
```

The outer 2-tuple's first element is the sum of every
`ModCallCount`. The list inside is sorted by descending
`ModCallCount`. Each module's function list is sorted by
descending `FuncCallCount` and may be filtered by the
`Limit` argument.

**Single-module 3-tuple shape.** Per `cprof.erl:327-340` and
`cprof.erl:368-383`, produced by `analyse/1` when the argument is a
module atom and by `analyse/2`:

```erlang
{Mod :: atom(),
 ModCallCount :: non_neg_integer(),
 [{MFA, FuncCallCount}, ...]}
```

A 3-tuple. The parser accepts this and surfaces it as a
single-module `CprofAnalysis` with `total_call_count` set to
`ModCallCount` (the only module's sum).

**`MFA` shape.** Always
`{Module :: atom(), Function :: atom(), Arity :: non_neg_integer()}`.
cprof never produces fun-form MFAs.

## Out of scope

### Out of domain

- **Profile control.** `cprof:start/0..3`, `cprof:stop/0..3`,
  `cprof:pause/0..3`, `cprof:restart/0..3`. This crate is
  read-only; control lives in the sibling `erly-cprof-blocking`
  crate (Status: ready), which composes `erly-rpc` for the wire
  layer and feeds results back through this parser.
- **Salsa, async.** ADR 0002 / 0003.
- **Logging.** Foundation crates return data; they do not log.

### Deferred (with engineering reason)

- **Criterion benchmarks.** Per the deferred-benchmark
  pattern: cold path, no hot caller yet.

### Speculative ergonomics (ship when a caller anchors the shape)

- **Streaming iterator.** v0.1 returns the parsed analysis as
  a `CprofAnalysis` containing `Vec<CprofModule>`. A streaming
  iterator is sugar over the vec; the working set is bounded by
  `loaded_modules * exported_functions` and comfortably fits in
  memory, so no caller is under pressure.

## Definition of done for v0.1

- `parse_bytes`, `parse_term`, `CprofAnalysis`,
  `CprofModule`, `CprofFunction`, `CprofError`
  implemented as documented (MFA values are `erly_symbols::Mfa`).
- Re-exports: `DecodeError`, `Term` (from `erly-etf`); `Atom`, `Mfa`
  (from `erly-symbols`).
- Real-fixture corpus committed under
  `crates/erly-cprof/tests/fixtures/`:
  - **typical-analyse-1/**: ETF bytes of `cprof:analyse(0)`
    after a workload that touches a stable
    `cprof_worker:sum_to/1` plus standard library functions.
    `Limit=0` so all functions survive.
  - **single-module/**: ETF bytes of
    `cprof:analyse(cprof_worker, 0)` -- the 3-tuple form.
  - **empty/**: ETF bytes of `cprof:analyse(0)` with cprof
    started but no workload run -- empty module list,
    `total_call_count == 0`.
- Differential oracle (ADR 0008) at
  `crates/erly-cprof/tests/fixtures/cprof_oracle.toml`,
  generated by `cargo xtask gen-cprof-oracle` driving
  `crates/xtask/oracles/cprof/probe.erl`. The probe reads
  each fixture's ETF bytes, decodes via OTP's
  `binary_to_term/1`, and emits a TOML reduction of the
  same shape the parser produces. Per fixture: total call
  count, per-module call count, top-20 functions by call
  count (sorted lex by MFA string).
- Per-error-variant unit tests using hand-built
  `erly_etf::Term` values.
- Property test (proptest): `parse_bytes` never panics on
  arbitrary bytes.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
- xtask subcommands `gen-cprof-fixtures`, `gen-cprof-oracle`
  with usage strings.
- All five gates green (build, test, clippy, fmt,
  check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are user-supplied ETF bytes or pre-decoded terms from
the user's own cprof recording. Same-access caveat applies.
ETF decode errors map to `CprofError::Etf` without panicking.
Shape errors map to `InvalidShape` / `InvalidCount` /
`InvalidMfa`.

## Performance budget

- Workload: post-mortem inspection of a cprof analysis term.
  Sizes range from a few hundred bytes (small workload) to a
  few hundred KB (analyse-all over a large code base).
- Budget: linear in input bytes. Memory is O(modules *
  functions) for the materialised vec.
- "Don't be embarrassing": a 1MB ETF blob with thousands of
  functions parses in well under 100ms on a modern host.
  Cold path; benchmarks deferred per the deferred-benchmark
  pattern.

## Test strategy

- **Unit tests.** Per-error-variant tests using hand-built
  `erly_etf::Term` values; per-shape tests for the 2-tuple
  vs 3-tuple form, empty module list, single-module
  list, MFA shape variations.
- **Real fixtures.** Three committed ETF blobs generated by
  `oracles/cprof/probe.erl` against the pinned OTP toolchain
  (two-step `gen-cprof-fixtures` / `gen-cprof-oracle`
  pattern).
- **Differential oracle.** Per ADR 0008. Probe re-decodes the
  ETF bytes through OTP's `binary_to_term/1` and emits the
  same comparison shape as the parser produces.
- **Property tests.** `proptest`: arbitrary bytes never
  panic for `parse_bytes`.
- **ADR 0018 probe tests.** `tests/probe.rs` (20 tests):
  positive cases for each of the three committed ETF fixtures
  and for cprof bytes captured from a real session; negative
  cases for 16 foreign formats (fprof trace, eprof text,
  DETS, disk-log, BEAM IFF, ETF nil, ETF atom-only, crash
  dump, Gleam cache, ETS snapshot, msacc ETF, boot script,
  empty bytes, all-zeros, truncated prefix, exact 4-byte
  magic).

## Runtime stance

Layer 3 composition crate. `parse_bytes` is sans-io;
`parse_term` is pure. No tokio, no async-std, no salsa
(ADR 0003). Std-only at the public surface plus
`erly-etf`, `erly-symbols`, and `thiserror`.
`#![forbid(unsafe_code)]`.

Serde is opt-in via the `serde` feature per ADR 0014. The feature
is off by default and pulls in the matching feature on
`erly-symbols` so embedded `Atom` values deserialize through
their validating constructor. The cprof types themselves derive
serde directly -- their only invariant is structural shape (any
combination of fields the parser can produce is valid; the
`total_call_count == sum(modules.mod_call_count)` relationship is
documentation of the source term's meaning, not an enforced
invariant). `CprofError` is intentionally **not** serde-derived --
errors are returned at the call site, not persisted.

## Open questions

1. **ImproperList tail.** `cprof.erl:372` carries
   `-dialyzer({no_improper_lists, analyse/2})`. The actual
   return values are proper lists -- the dialyzer pragma
   silences a false-positive about the `[C|MFA]` shape used
   internally. The parser does not need to handle improper
   lists. Document and move on.
2. **Limit-0 vs Limit-1 default.** `analyse/0` defaults to
   `Limit=1`. v0.1 fixtures use `Limit=0` to retain every
   function for differential testing. Real callers may
   pass `Limit > 0`; the parser does not care -- it accepts
   whatever entries the source term contains.

## Notes on design choices

- **Two entry points (`parse_bytes` and `parse_term`).** Same
  shape as other layer-3 crates that consume erly-etf
  output. Lets a caller that already decoded once skip the
  re-decode.
- **Single-module 3-tuple lifts to `CprofAnalysis`.** The
  alternative -- a separate `CprofModule` entry point --
  forces callers to branch on the cprof variant they
  recorded. Lifting to a uniform shape removes the branch.
- **`Limit > 0` not signalled in the parsed shape.** The
  source term does not carry `Limit`; callers who need it
  must record it alongside the term. We do not invent a
  field.
- **No `ModCallCount` consistency check.** The parser does
  not verify that
  `mod_call_count >= sum(functions[*].call_count)`. This is
  by design: when `Limit > 1` the relation is strict, and
  the parser is not in the business of replicating cprof's
  invariants.
