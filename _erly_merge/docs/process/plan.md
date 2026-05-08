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

**Phase 3, item 12: `rizer-rpc` scope doc.**

`rizer-erldist` is now `v0.1 ready` (commits 8fbcbd9 / a394152
/ 5803b98 / 850fa89 / 68346cf plus the scope-doc Status bump in
this commit). The crate has 81 tests passing (26 handshake +
51 connection + 4 oracle); the oracle surfaced a real bug
(rejectable flags were being treated as fatal rather than
masked) which was fixed before commit.

Next item: the `rizer-rpc` scope doc. Per the roadmap, rpc
sits on `rizer-erldist` and encodes typed
`rpc:call(Node, Mod, Fun, Args)` as a `gen_server` cast to
the `rex` server. Surface: `Rpc::call(...)` returns a
pending-id; `Rpc::poll(pending_id)` returns Status. Sans-io;
timeouts owned by the adapter. Reference:
`erts/doc/guides/erl_dist_protocol.md` (rpc message shape) and
`lib/kernel/src/rpc.erl` for the OTP implementation.

## Up next

- Phase 3, item 13: `rizer-rpc` skeleton at layer 4.
- Phase 3, item 14: `rizer-rpc` body + tests.
- Phase 3, item 15: `rizer-rpc` ADR 0008 oracle.
- Phase 3, item 16: `rizer-rpc` v0.1 ready close.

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
