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

**Phase 1, item 2: stub `rizer-symbols` crate skeleton.**

- `crates/rizer-symbols/{Cargo.toml, src/lib.rs}` with module
  structure matching the scope doc's surface (Atom, ModuleRef,
  Pid, Port, Ref, NodeName, AtomError, NodeNameError).
- Add `crates/rizer-symbols` to workspace members and to the
  xtask layer map at layer 1.
- Module shells only at this stage: types declared with `todo!`
  bodies and doc comments, no implementations. Implementation
  comes in items 3 and 4.
- `cargo build`, `cargo clippy --workspace --all-targets --
  -D warnings`, `cargo fmt --check --all`, `cargo xtask
  check-layers` all green. `cargo test --workspace` passes
  trivially (no tests yet).

Definition of done for this item: skeleton compiles cleanly,
layer map updated, all five gates green.

## Up next

**Phase 1, item 3: `Atom` type with property tests.**

- Hash-consed `Atom` with UTF-8 backing. Decode latin1 bytes
  -> UTF-8 at construction (rejecting invalid sequences with a
  typed error).
- Round-trip property: UTF-8 round-trips by identity; valid
  latin1 round-trips through decode + encode.
- Real-fixture test: atom table from a real BEAM, fixture bytes
  committed in `crates/rizer-symbols/tests/fixtures/` (any source
  of real BEAM artefacts is acceptable until the `rizer-fixtures`
  regeneration tool lands).
- Resolves the "atom interner shape" open question.
- Criterion benchmark for `Atom` hash + clone; the result lands
  inline in the scope doc's performance-budget section.

**Phase 1, item 4: `ModuleRef` and cross-language conversions.**

- `ModuleRef` carrying the language tag plus the canonical name.
- Conversions Erlang atom <-> Elixir module name <-> Gleam
  module path. Rules per the scope doc; pinned edge cases:
  Elixir bare-alias normalisation, Elixir double-prefix
  rejection, Gleam single-segment fallible decode.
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
- **`Pid` ergonomics.** Phantom-typed "trusted vs untrusted"
  distinction, or a single type with construction discipline?
  Decide during the rest-of-phase-1 work (`Pid` / `Port` / `Ref`
  / `NodeName`, currently in *Soon*).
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
