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

**Phase 4, item 21: cross-adapter integration test.**

`rizer-erldist-blocking` is ready (v0.1) and its
`tests/realotp.rs` already exercises the full
`epmd-blocking + erldist-blocking + rizer-rpc` stack
against a real OTP node, ending in an
`rpc:call(erlang, node, [])` round trip. This closes the
phase-4 cross-adapter validation in spirit; what remains for
this item is auditing whether a *separate* cross-adapter test
crate is warranted or whether the existing
`rizer-erldist-blocking/tests/realotp.rs` is the canonical
home.

Decision approach:
- If the existing test covers the cross-adapter wiring
  end-to-end (it does), the audit may simply confirm and
  close phase 4 by referencing it.
- If a separate `crates/rizer-integration/` crate is
  warranted (for tests that span more than two adapters,
  e.g. spawning a second OTP node), draft its scope doc
  per ADR 0005.

Definition of done:
- Verify the realotp test in `rizer-erldist-blocking` runs
  green against the `mise.toml`-pinned OTP toolchain.
- Decide: existing realotp test is the cross-adapter
  deliverable, OR a separate integration crate is needed.
  Document the decision in this plan's Recent discoveries.
- Phase 4 marked complete in `02-roadmap.md` (per-crate rows
  already flipped; phase-level status update if any).

## Up next

- Phase 5, item 1: `rizer-cluster` scope doc.
- Phase 5, item 2: `rizer-cluster` skeleton + body.
- Phase 5, item 3: `rizer-explorer` scope doc.
- Phase 5, item 4: `rizer-explorer` skeleton + body. The
  validation app -- exercises the foundation against a real
  cluster.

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

(empty)
