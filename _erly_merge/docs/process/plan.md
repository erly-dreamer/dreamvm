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

**Phase 3, item 10: `rizer-erldist` ADR 0008 oracle.**

Items 6-9 landed: scope doc (8fbcbd9), skeleton (a394152),
handshake state machine + 26 unit tests (5803b98), and
post-handshake framing + 51 unit tests (850fa89). The crate
has 77 passing unit tests and all five gates green; the
remaining v0.1 work is the differential oracle plus the
v0.1-close commit.

Oracle approach (per the scope doc Test strategy section):
`cargo xtask gen-erldist-oracle` drives a probe escript that
plays the acceptor side of the handshake against a real OTP
node initiating outbound. The probe spawns a fresh `epmd` on
a non-default port, hand-registers a `fake_node` claim
pointing at the probe's TCP listener, spawns an `erl -sname
client -setcookie ...` subprocess that calls
`net_kernel:connect_node('fake_node@host')`, accepts the
TCP connection, hand-encodes the acceptor side using known
wire-byte encoders, records every byte both directions,
emits oracle entries pinning each scenario.

The probe is genuinely complex; expect 400-600 lines of
escript plus xtask wiring. Curated scenarios per the scope
doc Test strategy: successful handshake, bad-cookie auth
fail, and a handful of post-handshake `Send`/`Link`/etc.
exchanges. Acceptor-bytes-from-OTP coverage (probe playing
initiator) lives in v0.2 unless this turns out cheap; called
out as Open question 8 sharpening.

## Up next

- Phase 3, item 11: `rizer-erldist` v0.1 ready close.
- Phase 3, item 12: `rizer-rpc` scope doc (sits on erldist).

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

## Recent discoveries

(empty)
