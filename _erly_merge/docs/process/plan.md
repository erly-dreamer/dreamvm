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

**Phase 1, items 5-8: `Pid`, `Port`, `Ref`, `NodeName`.**

Each is a typed identity carrying the canonical OTP-26 wire shape.
Constructable without a live connection. Open questions to resolve
during this work (see *Open questions* below):

- `Pid` / `Port` / `Ref` construction discipline: field visibility,
  invariant enforcement (`creation != 0`; `Ref::len` in `1..=5`),
  hand-implemented `PartialEq` / `Hash` for `Ref` if the derived
  impls consider the uninhabited tail.
- `NodeName` host syntax: strict `name@bare-host` only, or
  permissive enough for IPv6 literals and IDN hosts.

Definition of done: all four types implemented with the surface
described in the scope doc; open questions answered and noted
inline in the scope doc; property tests for `NodeName` round-trip
and malformed-input rejection; all five gates green.

## Soon

Phase 2 entry: scope doc for `rizer-etf`. Decode comes first;
encode is new work and unblocks distribution. Differential testing
against `binary_to_term/1` lands once a fixture / OTP-harness story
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
- **First foundation crate to hit 1.0.** Likely `rizer-etf`
  given its finite scope. Confirm or revise during phase 2.

## Recent discoveries

(empty)
