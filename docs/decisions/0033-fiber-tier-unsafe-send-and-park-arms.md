# 0033: The fiber tier (one audited `unsafe impl Send` + the fiber park arms)

Status: Accepted (implemented with increments D3.1-D3.4; fixed-residency
amendment 2026-08-14; C3 Store-home amendment 2026-08-21)
Date: 2026-07-12

Relates to: ADR 0029 (the v0.8 interop architecture: the fiber tier
is its Home 2), ADR 0031 (native selective receive; the fiber's
ref-scan park rides it and the take-first arm lands BESIDE it), ADR
0030 (exit-interrupt; `resolve_ready_trap` is the shared tail), ADR
0021 (the unsafe carve-out class this instantiates), ADR 0009 (unsafe
posture). Implements `docs/reference/rust-sdk/process-homes.md` Home 2 and
`03-env-and-suspend.md`; the maintained composition evidence is
`crates/dreamvm-sched/tests/fiber_integration.rs`.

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
  side table keyed by pid: a NEW seam with a cross-thread drop
  protocol (remote kills must defer the drop to the owning thread),
  leak risk, a second store the resume path consults, and it STILL
  needs the non-migration pin.

## Decision 1, option (A): `unsafe impl Send for FiberFuture`

One `unsafe impl Send` in `dreamvm-fiber::future` (the crate relaxes
the workspace `forbid` to `deny` for exactly that module, the
`dreamvm-term` kernel precedent). Soundness rests on two auditable
invariants:

1. **Polls happen on the pinned thread.** Current production has no resident
   steal, push, or handoff authority. A fiber remains on its static admission
   home for its complete lifetime, and only that scheduler owns its queue and
   drives it. Fiber spawn sets `flags.is_fiber`, and the hard thread stamp
   checks every poll independently of scheduling policy.
   **Amended 2026-07-12: see "Amendment: R5 pins a Scheduler, not a
   thread" below. The R5 pin alone does NOT establish this.**
2. **Drops happen on the pinned thread.** Exits route through the
   owning scheduler's drain (`exit_process` runs under that
   scheduler's `&mut`); the VM-halt teardown is the one documented
   exception, after sibling schedulers are joined.

Both invariants carry thread-identity assertions: the owning thread is
stamped at first poll and asserted on every poll and in `Drop`. A
tripped assertion is a scheduler invariant break, never user error.
(Originally `debug_assert`; promoted to a hard `assert!`: see the
amendment.)

Rejecting (B): it trades one narrow, twice-locked, asserted
assertion for a new cross-thread lifecycle protocol that reintroduces
the same wrong-thread-drop hazard at shutdown anyway.

### Amendment (2026-07-12): R5 pins a `Scheduler`, not a thread

Invariant 1 as originally written did not hold, and the gap was not in
the migration predicate: R5 genuinely prevents stealing. **The gap is
that a `Scheduler` can change OS thread.** The dist-less daemon did
exactly that: it drove BOOT slots inline on the `block_on` thread
(`run_boot_script` -> `BootExecutor` -> `scheduler.run_one()`), then
moved the whole `Scheduler` BY VALUE onto a fresh `dreamvm-scheduler`
thread (`drive_scheduler_until_signal` -> `std::thread::Builder::spawn(move
|| ...)`). A fiber spawned during boot (an ordinary
`dreamvm:spawn_native` child in an application's supervision tree) took
its first poll on the boot thread, pinned there, and was then resumed
from the run-loop thread for the rest of its life. R5 pins a process to
a *`Scheduler`*; soundness needs it pinned to a *`ThreadId`*, and those
coincide only if a `Scheduler` never changes OS thread. (The DIST path
was safe by accident: it drives `run_one` under `block_in_place` from
inside `runtime.block_on`, i.e. on one thread for the node's whole life.)

**Was it UB?** Probably not, in practice, and the register should not
claim otherwise. corosensei documents (`src/coroutine.rs`) that a
suspended coroutine CAN be sent to another thread *if every value live
on its stack at the suspend point is `Send`*; there is simply no way to
express that in the type system, which is why `Coroutine` is `!Send` by
construction. The scheduler relocation is a clean by-value move with a
happens-before edge: exactly what `Send` licenses. So the release
daemon was very likely fine.

**We keep the strong pin anyway.** A STACKFUL coroutine erases the check
that makes async Rust's `Send` inference work: if a user's fiber body
holds an `Rc` (or any `!Send` value) live across a park, nothing in the
type system catches it, and the relocation becomes genuine UB. That is
an unenforceable obligation on arbitrary user fiber bodies. So the tier
takes the STRONG, machine-checkable invariant (thread-pinning) over the
WEAK, unenforceable one (all live stack data is `Send`), and the
`debug_assert` becomes a hard `assert!`: a loud abort beats a silent
wrong-thread resume in a release binary.

**The mechanism that makes invariant 1 TRUE: deferred first poll.** An
UN-STARTED coroutine has an EMPTY stack, so moving it is trivially safe.
The invariant to establish is therefore not "never spawn a fiber at
boot" but:

> A fiber's FIRST poll must happen on the scheduler's final OS thread.

- `Scheduler::set_defer_fiber_polls(bool)` (default `false`). While set,
  `resume_completed_traps` SKIPS fiber processes: they stay
  `TrapWaiting`, their trap installed and RE-PUBLISHED (the pending-trap
  index is drain-once; a bare skip strands the fiber permanently).
- `Scheduler::claim_fiber_home_thread()` clears it, and is called from
  INSIDE the final drive loop, so the first poll, and the pin, land on
  the thread the scheduler lives and dies on.
- A host that cannot avoid relocation opts in before its first scheduler slot
  and claims on the final thread. The default `false` keeps ordinary hosts
  byte-identical.

**The fallback's visible cost.** A fiber's body does not run during an
explicitly deferred phase. The `dreamvm:spawn_native` fiber arm acknowledges
after pid/name/link creation rather than waiting for a body that cannot run.
This is available to unusual embedding hosts that truly must relocate a
scheduler, but it is not the daemon's normal lifecycle.

**Resolution (2026-07-13).** The daemon now creates the scheduler on a
dedicated `dreamvm-scheduler` thread and keeps boot, synchronous shim actions,
steady-state driving, and drop on that thread. Tokio workers handle I/O and
shutdown coordination. Boot-time `dreamvm:spawn_native` therefore uses the
ordinary proc-lib-shaped handshake: the body acknowledges initialization, the
link is scheduled, and only then does the caller receive success.

Proof: `dreamvm-sched/tests/fiber_thread_pin.rs` holds both ends against
the real scheduler (deferred fiber first-polls on the relocated thread;
undeferred one reproduces the abort), and acceptance element 8
(`tokenboard_fiber_tier.rs`) runs a boot-spawned, supervised fiber in a
real DEBUG daemon. The CLI regression
`synchronous_boot_actions_can_wait_for_a_native_fiber_body` drives the shared
boot executor through `-eval`, `-s`, and `-run`. Each action waits for a
monitored native fiber to finish before halting; the `-s` and `-run` cases load
their MFA from a committed Erlang fixture.

### Amendment (2026-08-21): C3 fixes Store home before fiber boot

The C3 resident authority cut supersedes the deferred-first-poll mechanism in
the earlier amendment. `ResidentStore` now owns every resident body, BEAM task,
and run-lane membership. Its first run claims one home thread, and every later
lease, fiber poll, composite close, shutdown sweep, and destructor remains on
that owner. A complete `Scheduler` may move only while it is unclaimed and
before any run entry. Runtime assembly therefore moves the whole scheduler to
its final thread before boot rather than driving boot and relocating afterward.

`Scheduler::set_defer_fiber_polls` and `claim_fiber_home_thread` are deleted.
There is no early-ready native-fiber path: every native fiber admission waits
for the real body initialization acknowledgement. A failure before that
acknowledgement is returned as initialization failure, and the exact startup
cleanup ticket remains attached until composite terminal close settles it.

The retained `unsafe impl Send for FiberFuture` now supports only transport of
an unpolled future inside that complete unclaimed scheduler graph. The hard
thread stamp remains an independent check on every poll and drop. It does not
authorize moving a claimed scheduler, a live resident, or an independently
detached fiber. The maintained proofs move an unclaimed scheduler to a
dedicated owner, create and deposit the fiber on that owner's thread-local
registry, and keep first poll through terminal destruction there.

## Decision 2: the resume protocol is an ambient per-poll channel

The trap seam polls futures WITHOUT process access (noop waker;
side-channel resolution), and the poller holds `&mut Process` around
each poll: exactly the shape of the shipped per-poll ambient-arena
mechanism (#47). The fiber transport mirrors it: the poller installs a
thread-local channel around each fiber poll (the `Resume` completion
payload IN), the suspending verb writes its park `Desire` and yields,
and the POLLER applies the desire to `Process` state after a
`Pending` poll. The future never touches the `Process`. Corosensei
generics stay unit; payloads ride the channel.

## Decision 3: the two fiber park arms (a substrate delta beside ADR 0031)

A5's `MailboxAwait` is REF-SELECTIVE by construction (refs-only match,
`{ok, Msg}` internal wrap, non-tuple messages excluded): it cannot
express the fiber's marquee `recv` (receive-any). Two arms, one per
physics:

- **`FiberPark::RecvAny` (the take-first arm, NEW):** parks with
  `trap_wants_mailbox` (A5's existing wake gate: every shipped wake
  site already re-polls on arrival), resolves scheduler-side via
  `Inbox::try_receive(any)` to the BARE head-of-queue term:
  byte-for-byte BEAM plain-receive semantics (FIFO). This is a new
  named resolution arm in the fiber poll wrap, deliberately NOT woven
  into `resolve_mailbox_await`.
- **`FiberPark::RecvRefs`:** maps 1:1 onto the A5 `MailboxAwait` spec
  (the `recv_refs` / gen_call-await verb); the A5-internal `{ok, Msg}`
  wrap is unwrapped at the fiber boundary.

`FiberPark::Sleep` rides the timer wheel. After the initial readiness check, a
parked fiber leaves the trap publication set. Mailbox arrival and fiber timer
expiry republish the trap for one new check; a stale deadline is rejected by
its process-held timer ref. This event-driven amendment replaces the original
per-slot polling first cut.

## Decision 4: exit semantics ride bytecode (zero new resolution seams)

A fiber process is a BEAM process whose SYNTHETIC one-function entry
calls a capture-free bootstrap BIF that pops the coroutine from a
token-keyed one-shot registry (the spawn factory threads the token
through the entry's args: BIFs receive no ambient caller pid) and
returns `NativeOutcome::Trap(FiberFuture)`. Completion and crash
therefore exit through EXISTING bytecode paths: `Ok` -> normal return,
exception -> abnormal exit: links, monitors, and reasons all ride
shipped machinery. A body panic is caught AT the poll (the trap seam
has no `catch_unwind`; shipped trap futures panic on tokio workers,
fibers panic IN the poll) and becomes `exit`-class
`{rust_panic, Msg}` via the shipped bounded reason builder.

## Consequences

- The fiber tier ships at experimental stability with ONE audited
  unsafe assertion, no new trap/resolution seams, and BEAM-faithful
  receive/exit semantics.
- Fixed residency and owner-only queue mutation keep every fiber on its
  admission scheduler. Any future owner-granted transfer must classify fibers
  as immovable and terminalize them on that owner. The thread stamps remain
  the independent tripwire and are hard assertions in release builds.
- A host may move only a complete unclaimed `Scheduler`, before its first run.
  The first run claims Store home; boot, fiber initialization, every poll,
  composite close, shutdown, and drop then stay on that final owner. There is
  no deferral or post-drive relocation protocol.
- The take-first arm is the precedent for further fiber park kinds
  (eval-completion, timer+refs combinations): a `FiberPark` variant +
  a readiness check in the fiber poll wrap, never a change to A5.
