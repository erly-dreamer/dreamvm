# rizer-cover-report

- **Tier:** 5
- **Phase:** 9 (coverage story completion)
- **Status:** ready (v0.1)
- **Depends on:** `rizer-cover` (tier 3, on-disk `CoverData`),
  `rizer-cover-types` (tier 4, the `CoverageSnapshot` model), `rizer-symbols`
  (tier 1). `serde` + `serde_json` for the coveralls renderer. Notably it does
  **not** depend on `rizer-cover-blocking`: the snapshot *model* lives in the
  low-tier `rizer-cover-types` crate, so a coverdata-only consumer renders
  reports without pulling in the live client's dist / RPC / anchor stack.

## What this crate is

The presentation half of the coverage story. `rizer-cover` parses an
on-disk `.coverdata` file and `rizer-cover-blocking` captures a live
`CoverageSnapshot` from a running node; both emit typed coverage data
and deliberately punt rendering. This crate consumes either and renders
the standard report formats a tool builder measuring coverage expects
to hand to CI, a coverage service, or a human: **lcov**, **Cobertura
XML**, **Coveralls JSON**, and a self-contained **HTML summary**.

It is a pure data-to-text consumer: no live-node dependency at runtime,
no I/O beyond producing strings. A tool builder who has coverage data
expects to report it; this is table-stakes for the coverage primitives
to be useful end-to-end.

## Scope

Both inputs normalise into one input-agnostic model, `CoverageReport`,
which every renderer consumes. Two adapters build it; four renderers
consume it. The model is the seam: renderers never see `CoverData` or
`CoverageSnapshot` directly, so a third input (a future merged/diffed
view from `rizer-cover-analyze`) plugs in by producing a
`CoverageReport`.

### Public API

```rust
/// Input-agnostic coverage report: a set of files, each with line,
/// function, and (where available) branch coverage.
pub struct CoverageReport {
    pub files: Vec<FileCoverage>,
}

pub struct FileCoverage {
    /// Source path (from `CoverData`'s `FileDecl`) or, for a snapshot
    /// without supplied paths, the module name. Used as lcov `SF:` /
    /// Cobertura `filename` / Coveralls `name`.
    pub name: String,
    /// The module this coverage belongs to.
    pub module: Atom,
    /// Per-line execution counts, ascending by line, one entry per
    /// instrumented line. A line absent from this list is "not
    /// instrumented" (Coveralls `null`), distinct from count 0 ("not
    /// hit").
    pub lines: Vec<LineCount>,
    /// Per-function counts (lcov `FN`/`FNDA`). Empty when the input
    /// carries no function-level data.
    pub functions: Vec<FunctionCount>,
    /// Branch coverage (lcov `BRDA`, Cobertura branch-rate). Empty
    /// unless the input is a branch-mode `CoverageSnapshot`.
    pub branches: Vec<BranchCount>,
}

pub struct LineCount { pub line: u32, pub count: u64 }
pub struct FunctionCount { pub name: Atom, pub arity: u32, pub line: u32, pub count: u64 }
/// lcov-shaped branch identity: a `(block, branch)` pair per source line.
pub struct BranchCount { pub line: u32, pub block: u32, pub branch: u32, pub taken: u64 }

impl CoverageReport {
    /// From an on-disk `.coverdata`. Source paths come from `FileDecl`;
    /// line counts are the summed bumps per line; functions are the
    /// distinct `(function, arity)` with their summed counts and lowest
    /// bump line. No branch data (`.coverdata` carries none).
    pub fn from_cover_data(data: &CoverData) -> Self;
    /// From a live snapshot. File `name` is the module name (the
    /// snapshot carries no source path -- see "source paths" below).
    pub fn from_snapshot(snap: &CoverageSnapshot) -> Self;
    /// From a live snapshot with a caller-supplied module -> source-path
    /// map (e.g. resolved from `rizer-project` or each module's `CInf`).
    pub fn from_snapshot_with_paths(
        snap: &CoverageSnapshot,
        paths: &BTreeMap<Atom, String>,
    ) -> Self;
}

/// Renderers. Each is a pure `&CoverageReport -> String`.
pub fn to_lcov(report: &CoverageReport) -> String;
pub fn to_cobertura(report: &CoverageReport) -> String;
pub fn to_coveralls(report: &CoverageReport) -> String;   // JSON
pub fn to_html(report: &CoverageReport) -> String;        // summary
```

### Format details (precise; cite the spec, do not invent)

- **lcov** (`geninfo(1)` / `lcov` tracefile format). Per file: `TN:`
  (empty test name), `SF:<name>`, one `FN:<line>,<name>/<arity>` +
  `FNDA:<count>,<name>/<arity>` per function, `FNF:`/`FNH:` totals,
  one `DA:<line>,<count>` per line, `LF:`/`LH:` totals, `BRDA:<line>,
  <block>,<branch>,<taken|->` per branch + `BRF:`/`BRH:`,
  `end_of_record`. Function name rendered `name/arity` (Erlang
  convention; documented divergence from C-name lcov).
- **Cobertura** (the Cobertura `coverage-04.dtd`). `<coverage
  line-rate=.. branch-rate=.. lines-covered=.. lines-valid=..>` ->
  `<packages>` (one package, name = "") -> `<classes>` (one class per
  file, `filename`) -> `<lines>` with `<line number= hits=
  branch=>`. Rates are covered/valid ratios. XML special chars
  escaped.
- **Coveralls** (`coveralls.io` JSON API `source_files`). `{
  "source_files": [{ "name", "source_digest", "coverage": [null | hit
  count per 1-based line, dense to max line], "branches": [line,
  block, branch, taken, ...] }] }`. `source_digest` omitted when no
  source text is available (it is optional in the API). Lines not
  instrumented are `null`.
- **HTML** summary: a self-contained (no external CSS/JS) page with a
  per-file table (file, lines found/hit/%, functions hit/%, branches
  hit/% when present) and an overall total row. HTML-escaped. See the
  deferred annotated-source note.

### Input -> model mapping (the asymmetries)

- **Source paths.** `CoverData` carries the path in `FileDecl`;
  `CoverageSnapshot` does not (it has only the module atom). So
  `from_snapshot` uses the module name as `name`;
  `from_snapshot_with_paths` lets a consumer supply real paths. This is
  a genuine OTP-data asymmetry (the on-disk format records the source
  path the BEAM `compile_info` carried; the live coverage tables are
  keyed by module), not a gap to paper over.
- **Counts vs hits.** `CoverData` bumps are always counts.
  `CoverageSnapshot` carries `hit: bool` plus an `Option<u64>`
  `call_count`; mapped to `count` as `call_count` when present, else 1
  for hit / 0 for miss. (lcov / Cobertura treat any positive count as
  covered, so the hit-only -> 1 mapping is faithful for the
  covered/uncovered distinction; the absolute count is simply unknown
  in non-counter modes.)
- **Branches.** Only a branch-mode `CoverageSnapshot` populates
  `branches`; `.coverdata` has none. `BranchCount`'s `(block, branch)`
  is derived from the snapshot's `BranchLabel` (the arm index within
  the branch node, the node line as the block discriminator).
- **Functions.** lcov `FN` needs a start line. `CoverData` uses the
  lowest bump line for the `(function, arity)`; a snapshot uses the
  lowest line in the function's `line_coverage`, or 0 when line data is
  absent (function-mode snapshot). Documented approximation.

## Out of scope

### Out of domain

- **Parsing report formats back in.** This crate writes lcov /
  Cobertura / Coveralls / HTML; it does not read them. There is no
  consumer for an lcov *parser* here, and round-trip is not the
  property that matters (the formats are terminal outputs).
- **Coverage diff / delta / baseline comparison.** That is
  `rizer-cover-analyze`'s domain (roadmap). This crate renders one
  report; it does not compute "what changed since baseline."
- **Capturing coverage.** `rizer-cover` (parse) and `rizer-cover-blocking`
  (capture) own that. This crate starts from their output.

### Deferred (with engineering reason)

- **Annotated-source HTML** (per-line hit/miss colouring over the
  actual source text). Engineering reason: it requires reading the
  source files, which a pure coverage-data consumer does not have and
  which neither input carries. Trigger: a consumer wires in a source
  resolver (`rizer-source` / a path map + file IO). The v0.1 HTML is
  the summary table, which is useful standalone and is the part that
  needs no source access.

## Definition of done for v0.1

- `from_cover_data`, `from_snapshot`, `from_snapshot_with_paths` build
  the model from the real shapes (verified against `rizer-cover` /
  `rizer-cover-blocking` types, not assumed).
- All four renderers produce spec-conformant output: lcov parses under
  the tracefile grammar, Cobertura XML is well-formed and
  DTD-shaped, Coveralls JSON round-trips through `serde_json`, HTML is
  well-formed and self-contained.
- Golden-file tests over a real committed `.coverdata` fixture (reuse
  `rizer-cover`'s `single-module` / `multi-module` fixtures) for each
  format; an empty report renders valid empty output per format.
- Scope doc matches the shipped API; layer registered at tier 8;
  `just preflight` green.

## Why no differential oracle (ADR 0008 N/A)

ADR 0008 mandates a differential oracle for crates touching an **OTP
format or protocol**. lcov, Cobertura, and Coveralls are
non-OTP tool-interchange formats with their own published specs; OTP
emits none of them and provides no reference to differential against.
The OTP-format boundary is upstream, in `rizer-cover` (which *does*
carry an ADR-0008 oracle against `cover`'s `.coverdata`) and
`rizer-cover-blocking`. This crate's correctness is against the **format
specs** (cited above), validated by golden-file tests over real
coverage inputs plus parse-back validity checks (serde_json for
Coveralls; well-formedness for XML/HTML). This is the same posture as
any renderer-tier crate; it is not an oracle gap.

## Trust model

Pure consumer of already-validated typed data (the format-crate
boundary already rejected malformed `.coverdata`; the live snapshot is
built from typed RPC replies). No untrusted input reaches this crate.
Rendering is total: any well-formed `CoverageReport` produces output;
there are no failure modes beyond allocation. Renderers return `String`
(no `Result`) for that reason.

## Performance budget

Workload: render one project's coverage (hundreds of modules, tens of
thousands of lines) to one format. Cold path (a CI step runs it once).
Budget: "don't be embarrassing" -- a single pass over the model per
renderer, strings built into one buffer with sufficient
`with_capacity`, no per-line reallocation storms. No benchmark gate at
v0.1.

## Test strategy

- **Golden-file tests** (the spine here, in place of an OTP oracle):
  load `rizer-cover`'s real `single-module` and `multi-module`
  `.coverdata` fixtures, build the report, render each format, and
  compare against a committed golden output. The golden files are
  hand-verified once against the format specs and regenerated
  deliberately.
- **Validity checks:** Coveralls output parses back through
  `serde_json` to the same structure; Cobertura and HTML are checked
  for well-formedness (balanced tags, escaped specials).
- **Snapshot adapter** unit tests with a constructed `CoverageSnapshot`
  (function / line / branch modes) asserting the model mapping,
  including the count-vs-hit and source-path-asymmetry rules.
- **Edge cases:** empty report, a module with zero hits, a line with a
  large count, a branch-mode snapshot, a path with XML/HTML special
  characters (escaping).
- **Fuzz target.** N/A -- this crate parses nothing; it only writes.

## Runtime stance

Sans-io, no async, no salsa. Pure functions over typed inputs. No
logging.

## Open questions

- ~~**Snapshot-type tier (the `rizer-cover-blocking` dep).**~~ **Resolved.**
  The snapshot model (`CoverageSnapshot` and sub-types) was relocated to a
  new low-tier crate `rizer-cover-types` (tier 4); `rizer-cover-blocking`
  re-exports it (its public surface is unchanged) and this crate depends on
  the types crate instead of the live client. That dropped this crate from
  tier 8 to tier 5 and removed the live stack (dist / RPC / anchor) from a
  coverdata-only consumer's dependency closure. The maintainer's decision to
  decouple was the forcing function.
- **Coveralls `source_digest`.** Emitted only when source text is
  available (it is optional in the API). Wires up with the same source
  resolver the annotated-source HTML deferral needs.
