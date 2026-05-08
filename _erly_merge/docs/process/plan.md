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

**Phase 3, item 16: `rizer-rpc` v0.1 ready close.**

`rizer-rpc` differential oracle landed in this commit:
`crates/xtask/oracles/rpc/{inputs,probe.erl}.toml`,
`crates/xtask/src/oracle.rs::gen_rpc_oracle` plus dispatch,
`crates/rizer-rpc/tests/fixtures/rpc_oracle.toml` (5
entries against OTP 28), `crates/rizer-rpc/tests/rpc_oracle.rs`
(2 tests). All 25 rizer-rpc tests pass; all five gates green.

The probe drives `gen_server:call({rex, FakeNode}, {call, M,
F, A, Gleader}, T)` directly because modern `rpc:call/4`
delegates to `erpc:call` + SPAWN_REQUEST -- which is out of
scope for v0.1's `rizer-erldist`. The legacy gen_server-to-
rex path is still present in OTP 28 (`rpc.erl:173`); the
oracle pins precisely that.

Fresh-eyes review verdict: `ready as-is`. Applied scope-doc
reconciliation in this commit (oracle schema simplification,
curated-scenarios list reconciliation, on_event-coverage gap
captured as Open question 5, badrpc/nodes scenarios captured
as Open question 6).

Next item: v0.1 ready close. Walk the ADR 0005 v0.1-close
checklist; bump scope-doc Status to `v0.1 ready`; update
the roadmap status column. Phase 3 closes here -- run the
phase-boundary reflection (loop.md "Boundary escalations":
five questions about phase 3 and what it taught us).

## Up next

- Phase 4 begins after the phase-3 boundary reflection.
  Item 17 is open: most-likely candidate is the
  `rizer-epmd-blocking` adapter scope doc, since the EPMD
  client is well-bounded and the smallest first adapter
  per the roadmap.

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

- **First foundation crate to hit 1.0.** Five crates now at v0.1
  ready (rizer-symbols, rizer-etf, rizer-beam-format, rizer-cookie,
  rizer-erl-ast). `rizer-etf`'s scope remains the most finite,
  and rizer-erl-ast has now exercised ETF heavily for Dbgi
  consumption with no surface gaps surfaced -- confirming
  rizer-etf as the leading 1.0 candidate. Decide after phase 3
  (the wire-protocol crates) exercises ETF on the distribution
  side too.
- **Deferred-benchmark ADR.** `rizer-beam-format` and
  `rizer-erl-ast` both v0.1-readied with workload-described
  performance budgets and Criterion deferred to v0.2. Whether
  this rises to an ADR depends on whether `rizer-erldist`
  follows the same posture (correctness-first, measure-on-
  consumer-demand) or whether protocol latency forces measured
  budgets at v0.1. Decide after phase 3 closes.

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
  (deferred to v0.2 when a consumer needs them), full
  mandatory-flag enforcement (v0.1 only checks Handshake23 +
  UnlinkId), dynamic-name initiator path, simultaneous-
  connection tiebreak, MD5 dependency posture, iterator-
  return shape, oracle: cross-version peers, oracle: probe-as-
  initiator (acceptor-bytes capture), proptest generators.

## Recent discoveries

(empty)
