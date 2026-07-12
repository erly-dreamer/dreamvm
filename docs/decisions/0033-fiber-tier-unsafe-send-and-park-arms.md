# 0033: The fiber tier -- one audited `unsafe impl Send` + the fiber park arms

Status: Accepted (implemented with increments D3.1-D3.4)
Date: 2026-07-12

Relates to: ADR 0029 (the v0.8 interop architecture -- the fiber tier
is its Home 2), ADR 0031 (native selective receive; the fiber's
ref-scan park rides it and the take-first arm lands BESIDE it), ADR
0030 (exit-interrupt; `resolve_ready_trap` is the shared tail), ADR
0021 (the unsafe carve-out class this instantiates), ADR 0009 (unsafe
posture). Implements `docs/rust-interop/01-tiers.md` Home 2 and
`03-env-and-suspend.md`; the composition evidence is
`spikes/fiber-integration/fiber_trap_spike.rs` (five proofs against
the real scheduler, zero new seams).

## Context

A fiber is a BEAM-visible process whose body is blocking-style Rust on
a VM-owned corosensei stack, parking on the mailbox instead of a
thread. The spike proved the composition: the coroutine wraps as an
ordinary trap future in the SHIPPED `Process.pending_trap` slot,
polled by `resume_completed_traps`, killed by the shipped
`exit_process` drop path. One friction point was load-bearing
(FRICTION #1): a corosensei `Coroutine` is `!Send` BY CONSTRUCTION,
and the shipped trap slot requires `Send + 'static`.

Two candidate resolutions:

- **(A) a dedicated `FiberFuture` newtype asserting `Send`** in one
  audited module, riding the shipped trap seam unchanged;
- **(B) a non-`Send` fiber slot.** Its honest form cannot be a field
  on `Process` (a `!Send` field makes `Process` `!Send` and breaks the
  multi-scheduler table); the real shape is a per-scheduler-THREAD
  side table keyed by pid -- a NEW seam with a cross-thread drop
  protocol (remote kills must defer the drop to the owning thread),
  leak risk, a second store the resume path consults, and it STILL
  needs the non-migration pin.

## Decision 1: option (A) -- `unsafe impl Send for FiberFuture`

One `unsafe impl Send` in `dreamvm-fiber::future` (the crate relaxes
the workspace `forbid` to `deny` for exactly that module, the
`dreamvm-term` kernel precedent). Soundness rests on two auditable
invariants:

1. **Polls happen on the pinned thread.** A fiber process is
   structurally unmigratable: it is permanently `TrapWaiting`, which
   `Process::is_migratable()` already pins, and BOTH migration exits
   (`grant_migration` pull, `try_push_rebalance` push) route through
   that one predicate. Belt-and-braces: fiber spawn ALSO sets
   `flags.migration_pinned` (pins even a hypothetically-`Runnable`
   fiber) and `flags.is_fiber`. A test pins both arms.
2. **Drops happen on the pinned thread.** Exits route through the
   owning scheduler's drain (`exit_process` runs under that
   scheduler's `&mut`); the VM-halt teardown is the one documented
   exception, after sibling schedulers are joined.

Both invariants carry DEBUG thread-identity assertions: the owning
thread is stamped at first poll and asserted on every poll and in
`Drop`. A tripped assertion is a scheduler invariant break, never user
error.

Rejecting (B): it trades one narrow, twice-locked, debug-asserted
assertion for a new cross-thread lifecycle protocol that reintroduces
the same wrong-thread-drop hazard at shutdown anyway.

## Decision 2: the resume protocol is an ambient per-poll channel

The trap seam polls futures WITHOUT process access (noop waker;
side-channel resolution), and the poller holds `&mut Process` around
each poll -- exactly the shape of the shipped per-poll ambient-arena
mechanism (#47). The fiber transport mirrors it: the poller installs a
thread-local channel around each fiber poll (the `Resume` completion
payload IN), the suspending verb writes its park `Desire` and yields,
and the POLLER applies the desire to `Process` state after a
`Pending` poll. The future never touches the `Process`. Corosensei
generics stay unit; payloads ride the channel.

## Decision 3: the two fiber park arms (a substrate delta beside ADR 0031)

A5's `MailboxAwait` is REF-SELECTIVE by construction (refs-only match,
`{ok, Msg}` internal wrap, non-tuple messages excluded) -- it cannot
express the fiber's marquee `recv` (receive-any). Two arms, one per
physics:

- **`FiberPark::RecvAny` (the take-first arm, NEW):** parks with
  `trap_wants_mailbox` (A5's existing wake gate -- every shipped wake
  site already re-polls on arrival), resolves scheduler-side via
  `Inbox::try_receive(any)` to the BARE head-of-queue term --
  byte-for-byte BEAM plain-receive semantics (FIFO). This is a new
  named resolution arm in the fiber poll wrap, deliberately NOT woven
  into `resolve_mailbox_await`.
- **`FiberPark::RecvRefs`:** maps 1:1 onto the A5 `MailboxAwait` spec
  (the `recv_refs` / gen_call-await verb); the A5-internal `{ok, Msg}`
  wrap is unwrapped at the fiber boundary.

`FiberPark::Sleep` rides the deadline clock; parked fibers are
re-checked per slot (the busy-poll first cut -- the event-driven wake
follow-up is a known-issues entry, owed before the tier drops its
experimental banner).

## Decision 4: exit semantics ride bytecode (zero new resolution seams)

A fiber process is a BEAM process whose SYNTHETIC one-function entry
calls a capture-free bootstrap BIF that pops the coroutine from a
token-keyed one-shot registry (the spawn factory threads the token
through the entry's args -- BIFs receive no ambient caller pid) and
returns `NativeOutcome::Trap(FiberFuture)`. Completion and crash
therefore exit through EXISTING bytecode paths: `Ok` -> normal return,
exception -> abnormal exit -- links, monitors, and reasons all ride
shipped machinery. A body panic is caught AT the poll (the trap seam
has no `catch_unwind`; shipped trap futures panic on tokio workers,
fibers panic IN the poll) and becomes `exit`-class
`{rust_panic, Msg}` via the shipped bounded reason builder.

## Consequences

- The fiber tier ships at experimental stability with ONE audited
  unsafe assertion, no new trap/resolution seams, and BEAM-faithful
  receive/exit semantics.
- The `is_migratable` predicate is now load-bearing for memory safety
  (not just scheduling correctness); any future migration path MUST
  route through it. The debug thread-stamps are the tripwire.
- The take-first arm is the precedent for further fiber park kinds
  (eval-completion, timer+refs combinations): a `FiberPark` variant +
  a readiness check in the fiber poll wrap, never a change to A5.
