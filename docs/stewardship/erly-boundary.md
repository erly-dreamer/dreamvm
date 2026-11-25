# The erly and DREAM boundary

erly provides reusable BEAM ecosystem primitives. DREAM assembles those
primitives into a particular VM and exposes its Rust SDK. Keeping that split
clear avoids two implementations of the same identity, codec, or protocol.

## Ownership test

Ask whether a Rust project that is not DREAM would want the functionality
without adopting DREAM's scheduler and process model.

- If yes, the reusable primitive belongs in erly.
- If it decides how this VM schedules, owns, executes, or exposes the primitive,
  it belongs in DREAM.

Apply the test to the underlying responsibility, not to the first consumer.
DREAM often discovers an erly requirement because it is the most demanding
consumer.

## Typical ownership

erly owns runtime-independent formats, identity types, sans-I/O protocol state
machines, and reusable OTP-compatible algorithms. Examples include ETF, BEAM
format parsing, distribution framing, cookies, EPMD, and canonical node
identities.

DREAM owns its interpreter and JIT, scheduler and reduction model, process and
mailbox integration, heap representation and GC, native traps, VM lifecycle,
and the adapters that connect erly protocols to DREAM-owned processes.

An algorithm being pure does not automatically make it an erly crate. Runtime
cost accounting, traps, process dictionaries, VM-owned tables, and exception
construction may be essential parts of a BIF's contract. Extract the reusable
calculation only when it has a useful boundary of its own.

## Self-standing crate identity for `erly-*`

Every `erly-*` crate is documented, tested, and publishable as an independent
Rust library. Its crate root, README, and rustdoc describe what the crate does
on its own merits as an ordinary Rust crate for BEAM formats, symbols, or
protocols, with zero DREAM VM coupling in its public API or documentation and
without defensive "no DREAM VM" disclaimers.

## Working across the boundary

For a generic primitive, change `erly-*` first and then consume it from
`dreamvm-*`. Keep the DREAM layer thin, but let it own conversions, scheduling
cost, cancellation, and BEAM exception mapping. `dreamvm-etf` wrapping
`erly-etf` is the intended shape.

If DREAM already contains a generic primitive, move it when active work provides
a real reason to touch the area. Do not create churn only to make the crate map
look theoretically pure, and do not preserve a fork merely because it already
exists.

Although `erly-*` and `dreamvm-*` live together in one unified Cargo workspace,
keep their ownership boundary strict and coordinate changes across both crate
families as one design. A temporary adapter is fine while both sides move; a
second long-lived identity or wire model is not.

## OTP services

Use the canonical OTP `.beam` implementation for supervisors, `gen_server`, the
application controller, and similar services unless a reusable Rust host has a
clear consumer and an explicit process-substrate seam. DREAM's retired Rust
application controller is not the default path; ADR 0012 records that decision.

This keeps BEAM semantics authoritative while leaving room for reusable native
services where they provide a concrete benefit.

## Review questions

Before adding a crate or wrapper, ask:

- Does erly already provide the identity, format, or state machine?
- Could the missing piece improve erly without importing a runtime?
- Which behaviour is generic, and which part is DREAM scheduling or ownership?
- Are conversions thin and explicit, or are they hiding a forked model?
- Is there a real consumer for the abstraction being introduced?

The answer may be a coordinated erly change, a DREAM-owned runtime component,
or no new abstraction at all.
