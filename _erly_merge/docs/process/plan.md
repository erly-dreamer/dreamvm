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

Phase 6 close-out is the next chunk: cumulative cross-crate
review across the appup/relup/release trio, doc audit
(architecture diagram, roadmap, plan.md drained), and phase-
boundary reflection answering loop.md's five questions
(what did this phase teach us; does the roadmap still feel
right; axes-of-growth observations; any ADRs earned/amended;
anything in *Eventually* sharp enough to promote).

`rizer-release` v0.1 closed: 43 tests, fresh-eyes review
verdict "ship after small fixes" addressed in same commit
(redundant `Atom::from_utf8`-with-`expect` collapsed into
`name_atom.clone()`; `sys.config.src` co-classification with
`sys.config` documented inline as rebar3 build-time
substitution variant; `AmbiguousReleaseVsn.vsns` doc tightened
to "first two distinct versions encountered"; tests added for
both-core-apps-absent (kernel reported first) +
`BadBeamPath` empty module name + hyphenated app names in
`parse_app_vsn_dir`). Tarball walker over OTP release
artefacts via flate2 + tar; `.rel` term shape parsed; raw
bytes for relup / .script / .boot / sys.config / vm.args.
Path-traversal rejection at the parser boundary as the one
resilience-axis check the trust model justified at v0.1.

## Up next

- Update `01-architecture.md` with the three new crates at
  layer 3 (rizer-appup, rizer-relup, rizer-release).
- Drain *Recent discoveries* if non-empty after the close-out
  commit.
- Close out the rizer-erl-term forcing-function open question
  with concrete v0.2 scope (now confirmed by all three
  consumers having shipped at v0.1).
- Phase 7 not started -- HCR safety primitives consumer
  (rizer-code-server-model + rizer-hcr-safety) is the next
  phase. Pull into *Now* when that work begins.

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

- **First foundation crate to hit 1.0.** Eleven crates now at
  v0.1 ready (rizer-symbols, rizer-etf, rizer-beam-format,
  rizer-cookie, rizer-erl-ast, rizer-epmd, rizer-erldist,
  rizer-rpc, rizer-spec, rizer-beam-diff, rizer-spec-diff) plus
  rizer-cluster / rizer-explorer on the application side. `rizer-etf` is the confirmed leading 1.0
  candidate: phase 3 exercised it on the distribution side
  via `rizer-erldist` (PASS_THROUGH payload + control-tuple
  shapes) and `rizer-rpc` (gen_call envelope construction)
  with no surface gaps surfaced. Pre-1.0 stewardship still
  permits design changes; the trigger to bump 1.0 is a
  consumer that wants the SemVer / Hyrum's Law contract
  ADR 0007 names. No such consumer exists yet; revisit
  when one appears.
- **View-/diff-crate oracle-inheritance pattern.** Three
  view-style crates (`rizer-spec`, `rizer-beam-diff`,
  `rizer-spec-diff`) shipped this phase. Two (rizer-beam-diff,
  rizer-spec-diff) ship without their own differential
  oracle, inheriting upstream coverage from
  `rizer-beam-format` / `rizer-spec` and supplementing with
  property tests + real-fixture pairs over their own surface.
  rizer-spec itself ships an oracle because its absform-decode
  path is structurally non-trivial. The pattern is documented
  per-scope-doc but not yet in ADR 0008. If a fourth view
  crate lands without an oracle, the ADR amendment earns its
  place. Until then, the per-scope-doc reasoning is sufficient.
- **`rizer-erl-term` foundation crate.** `rizer-appup`,
  `rizer-relup`, and `rizer-release` all parse Erlang term-
  source-text files (`.appup`, `.relup`, `.rel` -- consumed by
  `file:consult/1`). v0.1 of each ships `from_term` only,
  taking `&rizer_etf::Term` and leaving the source-bytes-to-
  term step to consumers. The foundation case for a shared
  layer-2 `rizer-erl-term` (the `file:consult/1`-acceptable
  subset of Erlang source: literal terms with `'` quoting,
  binaries, lists, tuples, maps, comments stripped) earns
  its place once all three crates have shipped at v0.1
  confirming the demand. Future `rizer-app-resource` (.app
  files, anticipated) is the fourth consumer. Land
  `rizer-erl-term` plus a v0.2 sweep adding
  `from_source_bytes` to the three crates as the next phase
  of this work.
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
