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

**Phase 1, item 1: scope doc for `rizer-symbols`.**

Tasks:

- Create `docs/crates/rizer-symbols.md` per ADR 0005.
- Declare scope: `Atom`, `ModuleRef`, `Pid`, `Port`, `Ref`,
  `NodeName`. Include cross-language module-name conversions
  (Erlang atom <-> Elixir module <-> Gleam slash-path).
- Out of scope: salsa adapters, term encoding (lives in
  `rizer-etf`), source-language identity (lives in
  `rizer-source`).
- Performance budget: hashing / cloning / comparing identity
  types is hot on every consumer; declare cheap-to-clone and
  benchmark `Atom` hash + clone once the type lands.
- Runtime stance: sans-io, `Send + Sync + 'static`, no salsa.
- Test strategy: round-trip property on latin1 / UTF-8 atom
  decoding; real-fixture test using atom tables from real BEAMs.

Definition of done for this item: scope doc lands, reads
consistently with ADR 0004 / 0005 / 0006, `cargo fmt --check` and
`cargo xtask check-layers` clean (build / test / clippy do not
apply to a doc-only commit).

## Up next

**Phase 1, item 2: stub `rizer-symbols` crate skeleton.**

- `crates/rizer-symbols/{Cargo.toml, src/lib.rs}` matching the
  scope doc's module structure.
- Add to workspace members and to the xtask layer map at
  layer 1.
- `cargo build`, `cargo xtask check-layers`, fmt, clippy all
  green.

**Phase 1, item 3: `Atom` type with property tests.**

- Hash-consed `Atom` with UTF-8 backing. Decode latin1 bytes
  -> UTF-8 at construction (rejecting invalid sequences with a
  typed error).
- Round-trip property: UTF-8 round-trips by identity; valid
  latin1 round-trips through decode + encode.
- Real-fixture test: atom table from a real BEAM (borrow a
  fixture from diarizer's test data, or generate one when the
  fixture harness lands).
- Resolves the "atom interner shape" open question.

**Phase 1, item 4: `ModuleRef` and cross-language conversions.**

- `ModuleRef` carrying the language tag plus the canonical name.
- Conversions Erlang atom <-> Elixir module name <-> Gleam slash-
  path. Match diarizer's existing functions where they apply.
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
  per-database? Affects ergonomics and memory. Decide during
  phase 1, item 3.
- **`Pid` ergonomics.** Phantom-typed "trusted vs untrusted"
  distinction, or a single type with construction discipline?
  Decide during the rest-of-phase-1 work (`Pid` / `Port` / `Ref`
  / `NodeName`, currently in *Soon*).
- **Differential-test harness portability.** Requires an OTP
  install; CI is fine, contributor environments may not be.
  Decide when the first format crate needs the harness.
- **First foundation crate to hit 1.0.** Likely `rizer-etf`
  given its finite scope. Confirm or revise during phase 2.

## Recent discoveries

(empty)
