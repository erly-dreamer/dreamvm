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

**Phase 6, item 1: `rizer-spec` scope doc.**

Phase 5 closed with `rizer-cluster` and `rizer-explorer` both at
`ready (v0.1)`. Phase-boundary checkpoint walked (loop.md step 6,
five questions); findings routed: feedback memory captured the
PM-skipped-review lesson; no ADRs earned this phase; roadmap
unchanged. Validation-app forcing-function contract held twice
(`rizer-cluster::system_info` plural -> singular,
`garbage_collection` field type widened for OTP 28+).

Phase 6 starts with `rizer-spec`: an Erlang `-spec` / `-type` /
`-opaque` / `-nominal` / `-callback` view over `rizer-erl-ast`
forms, plus a source-level pretty-printer. Output is a per-module
spec database keyed on `rizer-symbols` identities. Tier 3 per the
roadmap (consumes `rizer-erl-ast` and `rizer-symbols`).

Definition of done for this scope-doc-only chunk:
- `docs/crates/rizer-spec.md` lands with surface, out-of-scope
  classification (out-of-domain vs deferred), test strategy,
  performance budget, runtime stance, open questions.
- Roadmap row flips from `not started` to `scope doc landed`.
- No code yet; skeleton + body is item 2.

## Up next

- Phase 6, item 2: `rizer-spec` skeleton + body.
- Phase 6, item 3: `rizer-beam-diff` scope doc.
- Phase 6, item 4: `rizer-beam-diff` skeleton + body.
- Phase 6 continues with `rizer-spec-diff`, `rizer-appup`,
  `rizer-relup`, `rizer-release` (see `02-roadmap.md`).
- Pre-batch the next two scope docs before any skeletons land
  if cross-cutting decisions surface.

## Eventually

Phases 3-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Now* as they come into view.

## End state

`rizer` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

- **First foundation crate to hit 1.0.** Eight crates now at
  v0.1 ready (rizer-symbols, rizer-etf, rizer-beam-format,
  rizer-cookie, rizer-erl-ast, rizer-epmd, rizer-erldist,
  rizer-rpc). `rizer-etf` is the confirmed leading 1.0
  candidate: phase 3 exercised it on the distribution side
  via `rizer-erldist` (PASS_THROUGH payload + control-tuple
  shapes) and `rizer-rpc` (gen_call envelope construction)
  with no surface gaps surfaced. Pre-1.0 stewardship still
  permits design changes; the trigger to bump 1.0 is a
  consumer that wants the SemVer / Hyrum's Law contract
  ADR 0007 names. No such consumer exists yet; revisit
  when one appears.
- **Deferred-benchmark ADR.** All three protocol crates
  (`rizer-epmd`, `rizer-erldist`, `rizer-rpc`) v0.1-readied
  with workload-described performance budgets and Criterion
  deferred to v0.2 -- matching the format-crate pattern.
  The pattern is now consistent across 7 of 8 crates (only
  `rizer-symbols` had no benchmarks question). The
  convention is established; an ADR is not yet earned. If
  a future crate breaks the pattern (must measure at v0.1
  because a consumer's latency budget forces it), the ADR
  earns itself as a contrast point. Until then, the
  per-scope-doc convention is sufficient.

Crate-specific open questions live in the relevant scope doc:
- `docs/crates/rizer-etf.md` -- fuzz target, bulk-binary decode
  benchmark.
- `docs/crates/rizer-beam-format.md` -- owned wrapper, Docs /
  Type / Spec structural decoders, gzip-wrapper inversion,
  performance benchmarks, missing real fixtures.
- `docs/crates/rizer-cookie.md` -- auto-creation, XDG fallback,
  flag/env-var sources, length cap, atomic file creation (race
  window on concurrent `ensure_default` calls).
- `docs/crates/rizer-erl-ast.md` -- borrowed AST, exhaustive
  TypePredefined enum, streaming printer, position-info
  normalisation, performance benchmarks, fuzz target,
  cross-toolchain real fixtures, builder API, proptest
  generators, OTP-side printer round-trip leg in oracle,
  compile-time integer expressions in type ranges, oracle
  fingerprint depth.
- `docs/crates/rizer-epmd.md` -- persistent-connection handle
  shape (adapter), streaming decode, legacy ALIVE_REQ,
  EPMD_DUMP_REQ / STOP_REQ, rizer-symbols-typed surface, EPMD
  address override, proptest generators, oracle gap on
  `PORT2_RESP` non-empty extra.
- `docs/crates/rizer-erldist.md` -- atom cache + fragments
  (deferred with engineering reason: see scope doc), full
  mandatory-flag enforcement (v0.1 only checks Handshake23 +
  UnlinkId), dynamic-name initiator path, simultaneous-
  connection tiebreak, MD5 dependency posture, iterator-
  return shape, oracle: cross-version peers, oracle: probe-as-
  initiator (acceptor-bytes capture), proptest generators.
- `docs/crates/rizer-rpc.md` -- send-all-then-poll batching,
  `erpc` integration (lands when `DFLAG_SPAWN` lands in
  `rizer-erldist`), oracle reply-match coverage, dropped
  `{badrpc, _}` and `nodes/0` empty-list scenarios.

## Recent discoveries

(empty -- rizer-cluster v0.1 landed. Scope-doc adjustments
documented in Notes on design choices: `system_info` takes a
single key per call (not a list + fun-passing) to avoid
unverified `Term::Export` wiring; `Session::system_info`
assembles N round trips. OTP 28+ returns `max_heap_size` as a
map in `garbage_collection` process_info; field type widened to
`Vec<(Atom, Term)>` to match reality -- the OTP spec says
`[{atom(), non_neg_integer()}]` but practice differs in OTP 28.
These are recorded in the scope doc.)
