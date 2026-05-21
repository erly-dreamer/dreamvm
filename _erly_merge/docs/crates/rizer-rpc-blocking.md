# rizer-rpc-blocking

Status: ready
Release: v0.1
Layer: 5 (see xtask layer map; depends on `rizer-rpc`,
`rizer-erldist`, `rizer-etf`)

## What this crate is

The blocking glue that drives a sans-io `rizer-rpc` `Rpc` to
completion over a blocking `rizer-erldist` `Adapter`. It is the
`rizer-rpc` analogue of the `rizer-erldist` -> `rizer-erldist-blocking`
split: a sans-io state machine on one layer, and the synchronous
loop that pumps it on the next.

`rizer-rpc` does no I/O. To complete one call, a blocking client
repeats a fixed loop: poll the adapter for inbound events (bounded
by the remaining budget and an internal slice), feed them to the
`Rpc`, drain and send whatever the `Rpc` queued in reply, then check
the pending slot -- until the call resolves, the peer drops, or the
budget runs out. That loop had been copied verbatim into well over a
dozen `-live` client crates; a change to it (e.g. making the timeout
configurable) meant editing every copy, and a bug in it (the
`up_pending` stall investigation) meant tagging several copies to
find which one was firing. This crate holds the loop once.

## Scope

A single function, [`drive`], and its typed failure, [`DriveError`].

### Public surface

```text
pub fn drive<A: rizer_erldist::Adapter>(
    adapter: &mut A,
    rpc: &mut rizer_rpc::Rpc,
    pending_id: rizer_rpc::PendingId,
    timeout: Duration,
) -> Result<rizer_etf::Term, DriveError<A::Error>>;

pub enum DriveError<E: std::error::Error + 'static> {
    Timeout,        // per-call budget elapsed before a reply
    NodeDown,       // pending slot became Status::Unknown (e.g. after Closed)
    Adapter(E),     // adapter send/poll error, typed error preserved (#[source])
}
```

The caller enqueues the call on the `Rpc` (`Rpc::call` etc.), sends the
returned initial envelope, then hands the `pending_id` to `drive`.
`drive` only drains *subsequent* outbound the `Rpc` queues in reaction
to inbound events (alias cleanup, `MONITOR_P_EXIT`, ...). Consumers wrap
`drive` to attach a call label and map `DriveError` into their own error
type, so each crate keeps its error identity while the loop lives here.
The generic `DriveError<A::Error>` carries the typed adapter error as a
chained `source` rather than stringifying it, so a consumer can box it,
downcast it, or re-wrap it without losing the type.

## Out of scope

### Out of domain

- **Encoding and decoding.** `rizer-rpc` owns envelope construction and
  reply interpretation. `drive` threads an already-decoded reply `Term`
  back to the caller; it does not inspect it.
- **Multiplexed / concurrent driving.** `drive` drives one `pending_id`
  to completion. Driving several in-flight calls concurrently, or
  interleaving message processing with RPC completion, is the consumer's
  job (they own the `Rpc` and adapter between calls). This crate is the
  one-call-to-completion primitive, not a scheduler.
- **The orphan-aware install drive.** `rizer-anchor`'s
  `drive_install_pending` has load-bearing differences -- it inspects the
  event batch for `DistEvent::Closed`, treats adapter errors as
  "connection dropped" rather than propagating them, distinguishes
  timeout from disconnect via an `OrphanState`, and returns a decoded
  `Pid` -- so it stays local to `rizer-anchor`. It is a different
  algorithm, not a copy of this loop.
- **Async.** Sans-io / std-only. An async equivalent, if ever wanted,
  is a sibling, not a feature of this crate (mirrors the
  `rizer-erldist-blocking` / future async-adapter split).

### Deferred (with engineering reason)

None. The crate covers its declared domain (drive one pending RPC to
completion over a blocking adapter) completely. A multi-pending or
"drive until any of N resolve" variant is not deferred work waiting on
engineering -- it is out-of-domain above (no consumer drives multiple
pending ids through one call; the one that wants to composes `drive`
calls or owns the loop itself).

## Definition of done for v0.1

- [x] `drive` implements the canonical poll / on_event / drain-send /
  poll-status loop with a bounded per-call timeout.
- [x] `DriveError` preserves the typed adapter error (no stringify).
- [x] Unit tests cover all four exit paths (reply, timeout, node-down,
  adapter error) over `MockAdapter` plus a local poll-failing adapter.
- [x] Scope doc (this file) with Out-of-scope classified.
- [x] Registered in the xtask layer map (layer 5).
- [x] `just gate` green (fmt, clippy `-D warnings`, check-layers).

## Trust model

Inherits. `drive` trusts the `Rpc` and `Adapter` it is handed: the
`Rpc` is a validated state machine (protocol tier), the `Adapter`
surfaces decode errors as typed `Err` values, and reply decoding is
`rizer-rpc`'s responsibility. `drive` itself makes no trust decisions
about wire bytes -- it never sees them.

## Performance budget

A function extraction with zero overhead over the 23 hand-copied loops
it replaces: the same poll/drain/send sequence, the same 200 ms maximum
poll slice, no added allocation. Workload: one RPC round trip. Budget:
bounded by `timeout`; in the common case the loop runs two iterations
(send, then receive the reply). No benchmark: there is nothing to
measure that the inlined copies did not already do identically.

## Test strategy

Unit tests over `rizer_otp_harness::mock::MockAdapter` drive a
`mock_rpc()` exactly as the `-live` clients do (enqueue, send initial
envelope, `drive`), pinning each exit path. The adapter-poll-error path
uses a local poll-failing adapter -- the documented exception for a
failure shape the shared harness mock does not model.

No ADR-0008 differential oracle, and not via a carve-out: ADR 0008
governs format and protocol crates, and this crate is neither. It
encodes nothing and decodes nothing -- it orchestrates `rizer-rpc`'s
envelopes (pinned by `rizer-rpc`'s own oracle) and threads
already-decoded reply `Term`s through. There is no wire surface of its
own to pin, so ADR 0008 does not apply (this is distinct from the
ADR-0010 view-crate and ADR-0016 adapter-crate carve-outs, which are for
crates that *do* touch a format/protocol and inherit an upstream
oracle). Every `-live` crate's real-OTP suite drives real RPCs through
this loop, so its behaviour against a live node is exercised end-to-end.

## Runtime stance

Sans-io orchestration. The crate performs no I/O; the blocking happens
inside the consumer-supplied `Adapter::poll` / `Adapter::send`. Std-only,
no tokio / async-std (ADR 0002 spirit -- this crate sits at the same
seam as `rizer-erldist-blocking`, and the runtime choice belongs to the
consumer).

## Open questions

- **Could `rizer-anchor`'s orphan-aware install drive share a lower-level
  primitive with `drive`?** Both poll/drain/send/check-status, but the
  orphan variant's control flow (Closed-in-batch detection, error
  swallowing, `OrphanState`, `Pid` return) differs enough that factoring
  a shared inner step would obscure both. Revisit only if a third
  orphan-aware consumer appears.
