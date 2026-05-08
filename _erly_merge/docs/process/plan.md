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

**rizer-erldist + rizer-rpc: implement `ALIAS_SEND` (op 33).**

Real-OTP realotp test (phase 4 item 21) discovered OTP 28.3
sends `rpc:call` replies via `gen:reply` (`gen.erl:549-550`)
which on the wire is `DOP_ALIAS_SEND` (op 33), gated on
`DFLAG_ALIAS`. We currently mark `ALIAS_SEND` OOD ("deprecated,
replaced by `ALTACT_SIG_SEND`") -- but the deprecation is
forward-looking; OTP 28.3 still uses it. So `rpc:call` against
a real BEAM cluster cannot receive replies in v0.1: a
production-fit gap.

Definition of done:
- `rizer-erldist`: add `DFlag::Alias` to `DFlags::default()`;
  decode `DOP_ALIAS_SEND` (`{33, FromPid, AliasRef}` control
  tuple + PASS_THROUGH-prefixed message ETF); add
  `DistMessage::AliasSend { from, alias, message }`; move out
  of OOD into Scope in the scope doc; unit test pinning wire
  shape.
- `rizer-rpc::on_event`: match `AliasSend { alias, message }`
  against the pending-alias index (the alias on the wire is
  the alias-ref directly; no `[alias|Mref]` envelope). Unit
  test exercising the alias-reply path.
- `rizer-erldist-blocking/tests/realotp.rs`: tighten to assert
  the `rpc:call(erlang, node, [])` reply round-trip.
- Scope docs (`rizer-erldist.md`, `rizer-rpc.md`) updated with
  the new variant and the `*_TT` trace-token inheritance note.
- All five gates green.

## Up next

- Phase 4 item 21 (re-finalisation): close phase 4 once the
  realotp test asserts the round trip.
- Phase 5 items: `rizer-cluster` scope doc + skeleton + body;
  `rizer-explorer` scope doc + skeleton + body.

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

(distilled into Now: the realotp cross-adapter test
discovered OTP 28.3 sends `rpc:call` replies via
`ALIAS_SEND`/op 33, not via plain `Send`. Our v0.1 OOD
classification was wrong; surfaced as the current Now item.)
