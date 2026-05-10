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

**`rizer-tracer-client` (phase 9, layer 6).** Live streaming
trace consumer over `dbg:trace_client(ip, ...)`. Connects to
a remote `dbg`-driven IP port on a live BEAM node, ingests
the streaming binary frame format, and surfaces typed
`TraceEvent` values in real time. Layer 6 because it sits
above `rizer-erldist-blocking` (synchronous TCP client) and
reuses `rizer-trace-events`'s frame decoder. References:
`~/github/erlang/otp/lib/runtime_tools/src/dbg.erl`
(`trace_client/2,3`), the existing rizer-trace-events crate.

Definition of done:
- Scope doc written and reviewed (ADR 0005).
- Subprocess-free streaming adapter; sans-io connection
  driven by a synchronous reader on `rizer-erldist-blocking`
  (or a bare std::net::TcpStream if the dist handshake is
  not part of the protocol -- TBD in scope doc).
- Real-fixture corpus: trace-port-recorded session captured
  via xtask, replayed against the parser.
- Differential oracle: same `dbg:trace_client(file, ...)`
  digest pattern as rizer-trace-events.
- Layer check, clippy, fmt, tests green.

## Up next

Remaining candidates: Core Erlang text parser (in-crate
rizer-core-erlang completion; v0.2), fprof aggregator
follow-on (in-crate rizer-fprof completion; v0.2),
rizer-xref (layer 5, OTP xref re-implementation),
rizer-types (after diagnostics + callgraph). See roadmap.

## Eventually

Phases 7-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Now* as they come into view.

## End state

`rizer` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

- **First foundation crate to hit 1.0.** All foundation and
  protocol crates now at v0.1 ready. `rizer-etf` is the
  confirmed leading 1.0 candidate: exercised without surface
  gaps across phases 3, 6, and 7. Trigger is a consumer that
  wants the SemVer / Hyrum's Law contract ADR 0007 names; none
  exists yet. Revisit when one appears.
- **`LowLevelInstruction` consolidation.** rizer-relup
  defines a strict-subset enum to type-enforce the relup
  invariant; rizer-appup defines a unified enum carrying
  both high-level and low-level. Reconciliation
  (probably splitting rizer-appup::Instruction into
  HighLevel + LowLevel + a sum) earns its place when
  rizer-hcr-safety confirms which representation
  consumers prefer. Not earned at v0.1.
- **Deferred-benchmark ADR.** All three protocol crates and
  most format crates v0.1-readied with workload-described
  performance budgets and Criterion benchmarks deferred.
  Pattern is consistent across most crates. ADR not yet
  earned -- a future crate that breaks the pattern (must
  measure at first release because a consumer's latency
  budget forces it) is the contrast point that earns the
  ADR.
- **MD5-deferral / hash-crate ADR.** `rizer-dets` defers v9(c)
  header MD5 verification; `rizer-disk-log` defers per-entry
  MD5 verification on entries >=65528 bytes. Both with the
  same engineering reason: no rizer foundation crate has
  adopted a hash-crate dependency yet, so picking one
  unilaterally would commit the workspace to a default
  without evidence. ADR earned when a third crate cannot
  defer (e.g. a forensic-integrity consumer that needs MD5
  on first ship), at which point we name the consensus
  hash crate (md-5 / sha2 / ring / blake3) in an ADR and
  retroactively wire it into the deferred crates. Same
  shape as the deferred-benchmark question above.

- **rizer-spec-diff per-position consumer-facing data.** The
  internal classification compares per-position to produce
  the `ParameterNarrowed` verdict, but the consumer-facing
  variant is per-function. Per-position exposure lands when
  `rizer-types` provides typed-lattice support. Details in
  `docs/crates/rizer-spec-diff.md` Deferred section.

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.

## Recent discoveries

(empty)
