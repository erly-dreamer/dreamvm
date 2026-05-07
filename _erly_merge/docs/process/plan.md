# rizer plan

The rolling-resolution plan. Detail decreases with distance from
*Now*. Past items are pruned; the doc is forward-looking.

Target: <=150 lines. Far-term sections stay short by design --
detail in *Eventually* is a smell.

See `loop.md` for how to update this file.

## Update protocol

- Work moves *out* of *Now* when complete (deleted, not struck
  through).
- Items move *into* *Now* from *Up next* when work begins.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty discoveries section after a commit means the
  loop was not followed.
- *Eventually* mostly points at the roadmap; do not duplicate
  the roadmap here.

## Now

**Phase 1, item 3: `Atom` type with property tests.**

- Hash-consed `Atom` with UTF-8 backing. Decide and document the
  interner shape (resolves the open question below). Decode
  latin1 bytes -> UTF-8 at construction (rejecting invalid
  sequences with a typed error). Implement `from_utf8`,
  `from_latin1`, `from_str`, `as_str`, `as_bytes`, `Display`.
- Round-trip property tests: UTF-8 round-trips by identity;
  valid latin1 round-trips through decode + encode; length-cap
  rejection.
- Real-fixture test: atom table from a real BEAM, fixture bytes
  committed in `crates/rizer-symbols/tests/fixtures/` (any source
  of real BEAM artefacts is acceptable until the `rizer-fixtures`
  regeneration tool lands).
- Criterion benchmark for `Atom` hash + clone; the result lands
  inline in the scope doc's performance-budget section.
- Workspace deps for `proptest` and `criterion` declared in
  `Cargo.toml`; gates stay green.

Definition of done for this item: Atom is fully implemented per
the scope doc, all five gates green plus the new tests pass, the
"Atom interner shape" open question is closed with the resolution
inlined in the scope doc.

## Up next

**Phase 1, item 4: `ModuleRef` and cross-language conversions.**

- `ModuleRef` carrying the language tag plus the canonical name.
- Conversions Erlang atom <-> Elixir module name <-> Gleam
  module path. Rules per the scope doc; pinned edge cases:
  Elixir bare-alias normalisation, Elixir double-prefix
  rejection, Gleam single-segment fallible decode.
- Decide whether `ModuleRef::Elixir` parts include or exclude
  the implicit `"Elixir"` prefix; align the four conversion fn
  contracts with that choice. Update the scope doc to reflect
  the decision.
- Property tests for round-trip across language boundaries.

## Soon

Rest of phase 1: `Pid`, `Port`, `Ref`, `NodeName`. Each is a
typed identity carrying the distribution-protocol representation
(node + creation + serial / id / words). Constructable without a
live connection. `NodeName` validates `name@host`.

Phase 2 entry: scope doc for `rizer-etf`. Decode comes first
(diarizer's `term.rs` is the starting point). Encode is new
work and unblocks distribution. Differential testing against
`binary_to_term/1` lands once a fixture / OTP-harness story
exists.

## Eventually

Phases 2-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Soon* as they come into view.

## End state

`rizer` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

- **Atom interner shape.** Global lock-free interner vs scoped
  per-database? Affects ergonomics, memory, and `Atom`'s `Ord`
  shape (intern-id order vs lexicographic). Decide during
  phase 1, item 3.
- **`Pid` / `Port` / `Ref` construction discipline.** The
  skeleton declares all-`pub` fields, which lets callers create
  values that violate OTP invariants: `creation = 0` is reserved;
  `Ref::len` must be in `1..=5`; `Ref`'s derived `PartialEq` /
  `Hash` consider the trailing `ids` slots beyond `len`, so two
  logically-equal references with garbage tails compare unequal.
  Decisions to make: hide fields behind constructors with typed
  errors, or hand-implement `PartialEq` / `Hash` to mask the
  uninhabited tail and document the field invariants. Subsumes
  the previous "Pid trusted vs untrusted" question (a phantom-
  typed distinction is one option here). Decide during the
  rest-of-phase-1 work.
- **`NodeName` host syntax.** Strict `name@bare-host` only, or
  permissive enough to cover IPv6 literals (`name@[::1]`) and
  unicode IDN hosts? OTP allows the dist protocol to carry any
  atom; what we *validate* on construction is a separate choice.
  Decide during the rest-of-phase-1 work alongside `NodeName`.
- **Differential-test harness portability.** Requires an OTP
  install; CI is fine, contributor environments may not be.
  Decide when the first format crate needs the harness.
- **First foundation crate to hit 1.0.** Likely `rizer-etf`
  given its finite scope. Confirm or revise during phase 2.

## Recent discoveries

(empty)
