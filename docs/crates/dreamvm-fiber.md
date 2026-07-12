# dreamvm-fiber

Status: building (v0.8 D3 -- the fiber tier: corosensei-as-trap-future,
the `Fiber` handle, the suspend verbs). Consumed by
`dreamvm-host-runtime` (the `ProcessSpec::sync` spawn factory) and the
SDK (`dreamvm-native` re-exports). Experimental stability; NOT on the
acceptance critical path (10-increments D3: element 8 non-gating).
Milestone: v0.8 D3 (`docs/rust-interop/01-tiers.md` Home 2,
`03-env-and-suspend.md`, `10-increments.md` D3).
Layer: beside `dreamvm-bif-traits` (see
`crates/xtask/src/main.rs::layer_map`).

## What this crate is

The stackful-coroutine process tier: a BEAM-visible process whose
body is ordinary blocking-STYLE Rust running on a VM-owned stack,
parking on the mailbox-await machinery instead of a thread. A fiber
IS a `Process` whose entire execution is one `FiberFuture` living in
the SHIPPED trap slot (`Process.pending_trap`), polled by the
scheduler's `resume_completed_traps` -- the composition proven by
`spikes/fiber-integration` with zero new VM seams.

- `FiberFuture` -- the corosensei `Coroutine` wrapped as the trap
  future. Carries THE crate's one `unsafe impl Send` (see below).
- `Fiber` -- the body's ONE argument (`&mut Fiber`): owns the mailbox
  verbs (`recv`/`try_recv`/`recv_refs`) and `Deref`s to its
  `Env<CanSuspend>` (03's ownership triangle), so the whole Env
  surface is reachable through it.
- The suspend verbs bind to shipped seams: `recv*` -> A5 AwaitMailbox
  (ADR 0031), `sleep` -> the timer wake, `call` -> `gen_call_send`
  (plain-Mref) + A5 refs await, `eval` -> the C3 HostOp::Eval
  completion wake.
- The resume protocol: the coroutine's resume INPUT carries the
  per-poll activation context; `Fiber`'s interior is refreshed
  through the yield/resume exchange, so the body-scoped handle never
  outlives a poll's process borrow.

## The one unsafe (audited; ADR 0033)

A corosensei coroutine is `!Send` BY CONSTRUCTION; the shipped trap
slot requires `Send`. `FiberFuture` asserts `Send` in ONE small
module, sound under two invariants:

1. Polls happen on the pinned thread -- the R5 non-stealable pin,
   enforced at both migration exits beside the scheduler-bound-I/O
   pin (`grant_migration` + `try_push_rebalance`).
2. Drops happen on the pinned thread -- exits route through the
   owning scheduler's drain (the halt path is the one documented
   exception, after sibling threads are joined).

Both carry DEBUG thread-identity assertions (stamped at first poll,
asserted on every poll and in `Drop`). Everything else in the crate
denies unsafe.

## Tier contract (03)

- Spawn sets `message_queue_data = off_heap` (SHIPPED SpawnOpts flag)
  so message-backed borrows are sound across suspends.
- The GC-roots invariant: a suspended fiber's stack holds only
  detached `OwnedTerm`/`Delivery` -- kept true by the borrow law and
  guarded by a test, not emergent.
- No ambient TLS across suspends (the tier's defining hazard;
  documented, pinning makes stale-TLS resume-UB structurally
  impossible).
- Panic in the body -> caught at the poll boundary ->
  `{rust_panic, Msg}` abnormal exit. Kill -> `pending_trap` drop ->
  `force_unwind` runs destructors (spike-proven).
- The body first runs at the FIRST POLL, one+ slots after install;
  R3 charges pre-first-suspend compute there.

## What this crate is NOT

- Not the async/thread tiers (dreamvm-host-runtime `process_tier`):
  those never touch the native-await seam (03 "who may suspend").
- Not a general green-thread library: fibers exist to BE BEAM
  processes; the API gives no ambient spawn, no detached fibers.
- Not a public-stability surface yet: experimental tier, ships
  behind the SDK's experimental re-export banner.
