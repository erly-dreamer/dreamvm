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

**Audit-response + stewardship reframing pass: completing the
remaining crates.**

Five crates landed audit-response commits (symbols, etf, epmd,
erl-ast, erldist). Code-side fidelity / safety / API fixes are
in; gates green. Three crates still need work before phase 4
resumes:

1. **`rizer-beam-format`**. The audit's structural-re-encoding
   finding (encode() should re-emit decoded chunks from their
   structural form, not byte-echo) was attempted in a stash
   that broke the byte-for-byte round-trip property because the
   re-encoder emits classic-form `AtU8` while the committed
   fixtures are OTP 28+ long-form. Needs a focused redo that
   preserves the input AtU8 form (classic vs long-form) on
   re-encode, plus the rest of the audit findings (BadFormSize
   doc/code disagreement, AtomTableMalformed error-variant
   reorganisation, encode() Result-ification with size cap,
   LineTable version guard, lookup_atom reference-return,
   Decompress error type, Elixir version-tag forward-compat).
   Scope-doc reframing also outstanding.

2. **`rizer-rpc` scope-doc reframing + flipped in-scope work.**
   Tool-builder test on the existing Out-of-scope entries
   (multicall / sbcast / abcast / eval_everywhere, block_call,
   group-leader override, on_disconnect, send-all batching).
   Several flip in-scope; implement them before status bumps.
   `erpc:call` stays deferred behind a concrete engineering
   blocker (`rizer-erldist` v0.2 spawn opcodes).

3. **`rizer-cookie` scope-doc reframing.** Smaller surface --
   primarily evaluating cookie auto-creation, `-setcookie`
   plumbing, and env-var sources against the tool-builder test.
   Status field rename + adapter-language polish.

In-flight scope-doc reframing: `rizer-erl-ast` and
`rizer-erldist` got code-side fixes only; the Status field
rename, Out-of-scope reorganisation, and adapter-language
update are pending follow-ons.

Remaining wrap-up after the three crates land:

- `02-roadmap.md` per-crate at-a-glance row refresh.
- Fresh-eyes code-review pass over the cumulative audit-
  response diff (loop step Q9 over the multi-commit chunk).

Phase 4 (`rizer-epmd-blocking`, `rizer-erldist-blocking`,
adapter integration) resumes after the wrap-up.

## Up next

- Phase 4, item 17: `rizer-epmd-blocking` scope doc.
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
