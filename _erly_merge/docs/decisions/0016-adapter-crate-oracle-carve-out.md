# 0016: Adapter-crate oracle carve-out

Status: Accepted (amends ADR 0008)
Date: 2026-05-10

## Context

ADR 0008 declared the differential-oracle discipline as the
canonical way format and protocol crates verify their behaviour
against OTP. Each format / protocol crate ships a committed
oracle file under `crates/<name>/tests/fixtures/`, regenerated
deliberately via `cargo xtask gen-<crate>-oracle`. ADR 0010
amended this for *view* crates (inherit when logic is structural
selection over already-validated inputs).

A second pattern has surfaced through phase 3 / phase 4 / phase 9
that ADR 0008's plain reading does not cover: **adapter crates**.
These wrap a sans-io foundation crate with an I/O strategy --
typically blocking TCP, blocking file I/O, or a generic `Read`
source -- without re-decoding the wire format. The wire-format
correctness is owned by the upstream sans-io crate's oracle. The
adapter's value-add is buffered I/O and lifecycle.

The shape is named in `02-roadmap.md`'s adapter-crate-cadence
note ("the discipline is scope-doc -> skeleton -> implementation
-> integration test against a real OTP node ... the oracle lives
one layer down"), and four scope docs cite it as
"ADR 0008's adapter-crate carve-out":

- `rizer-epmd-blocking` (TCP I/O over `rizer-epmd`)
- `rizer-erldist-blocking` (TCP I/O over `rizer-erldist`)
- `rizer-tracer-client` (generic `Read` over
  `rizer-trace-events` framing)
- `rizer-trace-blocking` (live-tracing lifecycle composing
  `rizer-rpc` + `rizer-erldist-blocking` + `rizer-tracer-client`)

The pattern is real and load-bearing, but it lives only in a
roadmap note and as scope-doc precedent. Future adapter authors
either re-derive the rationale from scratch or skip the question.
A reviewer arriving on a new adapter crate has no durable record
to anchor "why doesn't this need an oracle?" against. ADR 0010's
view-crate amendment is the precedent for promoting an
ADR-008-relative carve-out into the durable record; this ADR is
the parallel move for adapter crates.

## Decision

An adapter crate **inherits the oracle discipline from its
upstream sans-io crate** when:

1. Its inputs come from a foundation / protocol crate that
   itself ships an ADR-0008 oracle (or from a successor adapter
   whose own discipline is recursively justified).
2. Its core logic is *threading bytes* between an I/O source
   and the upstream decoder/encoder -- buffered reads, framing
   from a `Read` source, write coalescing, blocking-call
   sequencing -- not *interpreting* wire format.
3. The crate's correctness can be defended by:
   a. Per-error-variant unit tests for I/O failure modes
      (truncation, unknown framing op, broken pipe, oversized
      frame).
   b. An in-process integration test (typically a `TcpListener`
      thread or a real OTP subprocess) that exercises end-to-end
      lifecycle.
   c. Unit-level coverage of any state the adapter owns beyond
      the upstream decoder (timer wheels, write buffers, lifecycle
      flags).

An adapter crate does **not** qualify for the carve-out when:

1. It implements its own wire format (e.g. an adapter that adds
   a framing layer the upstream crate does not parse).
2. It introduces a behavioural choice the upstream cannot
   pin -- a deliberate divergence from OTP, a layered protocol
   above the foundation's, or a heuristic the upstream does not
   model.
3. It composes multiple foundation crates such that it
   introduces *cross-crate* interaction logic with bias risk
   (the trace-events-plus-distribution adapter would qualify
   here only if it interprets messages, not if it just shuttles
   bytes).

The carve-out covers the **oracle file**, not the integration
test. Every adapter crate still ships an integration test
against the relevant transport (a `TcpListener`, a real OTP
subprocess, or a similar end-to-end exercise). What changes is
whether that test is diff-checked against a committed oracle
file or just structurally asserted (event counts, post-condition
trace state, framing byte parity).

### The phase-3 / phase-9 exemplars

| Crate                    | Inherits or owns | Reason |
| ------------------------ | ---------------- | ------ |
| `rizer-epmd-blocking`    | Inherits         | Threads TCP bytes through `rizer-epmd`'s sans-io decoder. No own framing, no own behavioural choice. |
| `rizer-erldist-blocking` | Inherits         | Threads TCP bytes through `rizer-erldist`'s sans-io state machine. Owns the timer wheel + write coalescing; both unit-tested. |
| `rizer-tracer-client`    | Inherits         | Threads `Read` bytes through `rizer-trace-events` framing. Re-implements the small `dbg.erl:read_term/2` framing locally for `Read` (vs `&[u8]`); the framing is doc-pinned and tested via cursor-fed fixtures from the upstream oracle. |
| `rizer-trace-blocking`   | Inherits         | Composes `rizer-rpc`, `rizer-erldist-blocking`, `rizer-tracer-client`, `rizer-trace-events`. Adds recipe encoding (golden-ETF unit tests cover) and lifecycle (integration test pair against OTP 28). No new wire format, no behavioural divergence. |

A future adapter that wraps `rizer-erldist` with `rustls` (a
hypothetical `rizer-erldist-tls-blocking`) would also inherit:
the TLS layer below the dist framing has no rizer-side wire
format to pin. A future async sibling (`rizer-erldist-tokio`)
would inherit by the same logic.

## Consequences

- Adapter-crate scope docs no longer relitigate the oracle-or-not
  question from first principles. They cite this ADR.
- The amendment narrows ADR 0008's "format / protocol crates ship
  oracles" to its intended scope: crates that decode wire bytes or
  interpret canonical formats. Adapter crates that thread bytes
  through an already-tested decoder inherit per the criterion above.
- The "owns" path is conservative: when an adapter introduces
  any wire-format-equivalent decision the upstream cannot pin, an
  oracle is the right tool. False positives (an inherits-eligible
  adapter ships an oracle it didn't strictly need) are cheap.
  False negatives (an owns-eligible adapter ships without one) are
  the failure mode this carve-out is designed to *avoid*
  weakening.
- The exemplar table is the audit trail for the four phase-3 /
  phase-9 adapters. Future adapter crates either match an existing
  pattern (inherits, like the four above) or earn a place in the
  "owns" column by naming the specific bias-risk-bearing logic.
- ADR 0008 stays "Accepted"; ADR 0010 stays "Accepted"; both
  cover their original scopes unchanged. ADR 0008 will gain a
  header note pointing here, parallel to the existing pointer to
  ADR 0010.
- The adapter-crate-cadence note in `02-roadmap.md` is now a
  process aid; the durable rule lives here.

## What this does not say

This ADR does not exempt adapter crates from per-error-variant
unit tests. Inheritance covers the *oracle*, not the test
strategy as a whole. Every adapter still tests its own failure
modes (truncated reads, broken pipes, oversized frames) through
hand-built byte sequences.

It does not generalise to higher-layer composition crates that
*interpret* the data they receive. `rizer-cluster` (layer 6)
composes adapters and decoders but adds typed projections of
RPC replies; it would re-evaluate against this ADR's criterion
crate-by-crate. The `process_info` reply parser, for instance,
involves OTP-keyword-list interpretation -- the equivalent of
ADR 0010's "owns" column. The criterion is the load-bearing
guidance, not the phase-3 / phase-9 examples.

It does not say live-differential testing against OTP is banned
for adapters. ADR 0008's "What this does not say" already allows
ad-hoc live-differential exploration; for adapter crates that is
typically the integration-test shape (a real OTP subprocess
driven by an escript) rather than a committed oracle file. The
trade-off is the same: faster CI vs. richer ad-hoc verification.
The integration tests stay in the test suite; live-differential
ad-hoc work stays in xtask probes.
