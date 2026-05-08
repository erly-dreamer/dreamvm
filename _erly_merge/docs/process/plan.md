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

**Phase 4, item 17: `rizer-epmd-blocking` scope doc.**

The audit-response and stewardship-reframing passes closed in
this chunk of commits. All eight foundation / protocol crates
re-readied under the new bar (`Status: ready` + `Release: v0.1`,
Out-of-scope reorganised into Out-of-domain + Deferred-with-
engineering-reason, adapter-language updated, audit findings
addressed). The roadmap at-a-glance table reflects the new
status format across all rows.

What landed in this pass:

- Audit-response code commits across symbols, etf, epmd,
  erl-ast, erldist, rpc, beam-format. Fidelity vs OTP, type-
  invariant tightening, error-variant accuracy, perf hot-path
  reductions, doc-vs-code corrections, dead-code removal.
- Scope-doc reframings across all eight crates.
- New in-scope rpc work: `Rpc::block_call`,
  `Rpc::call_with_gleader`, `Rpc::on_disconnect`. `multicall`
  family classified out-of-domain in rizer-rpc with a pointer
  at the anticipated `rizer-cluster`.
- New in-scope cookie work: `ensure_default`, `create_at_path`
  (CSPRNG-backed cookie generation matching OTP's alphabet).
- New Elixir `Dbgi` real fixture for rizer-beam-format.
- A code-review pass on the first half of the diff caught:
  dead `BadIdentity` variant (removed), too-lenient compressed-
  zlib test (tightened), erldist oracle scenario-presence
  guard (added per-scenario name lookup), compressed-encode
  deferral wording (rewritten to lead with the measurement gap).

One audit finding deferred with a concrete engineering reason:
`rizer-beam-format`'s structural re-encode of decoded chunks
(AtU8, ExpT, ImpT, LocT, Line, LitT). Preserving byte-for-byte
round-trip requires tracking the per-chunk wire form (classic
vs OTP 28+ long-form `AtU8`; OTP 27 compressed vs OTP 28+
uncompressed `LitT`); concrete blocker on the borrowed-vs-
owned `ParsedBeam` ownership shape (open question 1 in the
scope doc).

Phase 4 picks `rizer-epmd-blocking` first per the roadmap's
lightest-adapter-first rationale.

## Up next

- Phase 4, item 18: `rizer-epmd-blocking` skeleton + body.
- Phase 4, item 19: `rizer-erldist-blocking` scope doc.
- Phase 4, item 20: `rizer-erldist-blocking` skeleton + body.
- Phase 4, item 21: integration test against a real OTP node
  using both adapters together.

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
  flag/env-var sources, length cap.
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
- `docs/crates/rizer-rpc.md` -- group-leader override,
  send-all-then-poll batching, `Rpc::on_disconnect()` for
  nodedown handling, `erpc` integration (lands when
  `DFLAG_SPAWN` lands in `rizer-erldist`), oracle reply-match
  coverage, dropped `{badrpc, _}` and `nodes/0` empty-list
  scenarios.

## Recent discoveries

(empty)
