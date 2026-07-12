# dreamvm-fiber

Status: building (v0.8 D3 -- the fiber tier: corosensei-as-trap-future,
the `Fiber` handle, the suspend verbs). Consumed by
`dreamvm-host-runtime` (the `ProcessSpec::fiber` spawn factory) and the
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
- The suspend verbs bind to shipped seams. The mailbox family splits in
  TWO by construction (ADR 0032, the D3 mailbox adjudication):
  - `recv` / `try_recv` (any message) -> `Desire::MailboxAny` -> a
    take-FIRST resolution (`Inbox::try_receive`, head-of-queue FIFO)
    delivering the BARE term. A5's `mailbox_await` is ref-SELECTIVE and
    cannot express recv-any, so this is a distinct arm beside it.
  - `recv_refs` / the gen_call reply await -> `Desire::MailboxRefs` ->
    the A5 AwaitMailbox machinery (`take_matching`, ADR 0031), with the
    `{ok, Msg}` A5 wrap unwrapped at the fiber boundary.
  `sleep` -> `Desire::SleepMs` -> the timer/deadline; `call` ->
  `gen_call_send` (plain-Mref) + a `MailboxRefs` await; `eval` -> the C3
  HostOp::Eval completion wake.

## Spawn bootstrap (the exit story rides bytecode)

A fiber process is an ordinary BEAM process whose SYNTHETIC entry
(`dreamvm_fiber:boot/1`) calls the capture-free bootstrap BIF
(`registry::fiber_bootstrap`), which pops the built `FiberFuture` from
a one-shot thread-local registry and returns it as the trap future --
so the process parks `TrapWaiting` on its own body and exits through
the SHIPPED normal/abnormal paths (the trap resolves, `X[0]` holds the
result, `Return` runs, the process exits). No new resolution seam.

Because a `BifFn` receives only its arguments (never the caller pid),
the spawn factory deposits the fiber under a one-shot integer `token`
and the synthetic entry passes that token AS ITS ARGUMENT; the
bootstrap reads `args[0]` and pops the matching fiber. The registry is
`thread_local`: a `FiberFuture` is thread-affine (the ADR-0032 `unsafe
impl Send` is sound only while it never changes threads), and deposit +
take both run on the owning scheduler thread.
- The resume protocol: the coroutine's resume INPUT carries the
  per-poll activation context; `Fiber`'s interior is refreshed
  through the yield/resume exchange, so the body-scoped handle never
  outlives a poll's process borrow.

## The one unsafe (audited; ADR 0033)

A corosensei coroutine is `!Send` BY CONSTRUCTION; the shipped trap
slot requires `Send`. `FiberFuture` asserts `Send` in ONE small
module, sound under two invariants:

1. Polls happen on the pinned thread. TWO mechanisms, and both are
   needed:
   - The R5 non-stealable pin, enforced at both migration exits beside
     the scheduler-bound-I/O pin (`grant_migration` +
     `try_push_rebalance`). This keeps a fiber on its owning
     *`Scheduler`*.
   - `Scheduler::set_defer_fiber_polls` keeps scheduler-affinity from
     diverging from THREAD-affinity. R5's pin is only the same claim if
     a `Scheduler` never changes OS thread -- and the daemon's does (it
     drives boot inline, then moves the scheduler by value onto its own
     thread). A relocating host defers fiber polls until it is on its
     final thread, so the FIRST poll -- and the pin -- land there. An
     un-started coroutine has an empty stack, so the move is safe.
     See the ADR 0033 amendment.
2. Drops happen on the pinned thread -- exits route through the
   owning scheduler's drain (the halt path is the one documented
   exception, after sibling threads are joined).

Both carry HARD thread-identity assertions (stamped at first poll,
asserted on every poll and in `Drop`) -- not `debug_assert`: a
wrong-thread resume that is compiled out of release is exactly the
failure mode this tier cannot afford. Everything else in the crate
denies unsafe.

The strong pin is deliberate. corosensei documents that a suspended
coroutine CAN move threads if every value live on its stack is `Send`,
but a stackful coroutine erases the check that makes async Rust's `Send`
inference work: an `Rc` held across a park in a user body would make a
relocation UB and nothing would say so. Machine-checkable beats
unenforceable.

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

## Public surface (D3 inc 5)

The fiber body's ONE argument is `&mut Fiber` (`03`'s ownership
triangle). `Fiber` owns the RECEIVE verbs, each a per-verb shim over
the ambient channel (`record_desire` + `yielder.suspend` +
`take_resume`):

- `recv::<T>() -> Delivery<T>` -- infinity receive-any (head of queue,
  classified via `dreamvm-messaging`).
- `try_recv::<T>() -> Option<Delivery<T>>` -- the head message if one is
  already queued (a zero-deadline probe: yields once so the poller can
  inspect the mailbox, never waits for a new message).
- `recv_for::<T>(Deadline) -> Result<Delivery<T>, RecvTimeout>` -- the
  `receive .. after` deadline arm.
- `recv_refs::<T>(&[Ref], Deadline) -> Result<Delivery<T>, RecvTimeout>`
  -- selective receive by ref-equality (the scatter-gather gather half;
  the A5 `{ok, Msg}` wrap is stripped scheduler-side).
- `sleep(ms)` -- timer park.

`FiberFuture::from_body(FiberBuild, body)` wraps a
`FnOnce(&mut Fiber) -> FiberOutcome` body into the trap future (building
the coroutine on a `stack_bytes` stack), so `corosensei` never leaves
this crate -- the host tier hands in a plain closure. `FiberBuild`
carries the init-ack hook (fired at the first receive verb) and the
pre-ack-fault hook (fired if a caught panic ends the body), which
`dreamvm-host-runtime`'s `ProcessSpec::fiber` factory wires to the D1
`AckLatch`.

### The Env residual (03's sanctioned per-verb shim)

`03` specifies `Fiber` deriving (`Deref`) to an owned `Env<CanSuspend>`
so `fib.send(..)` / `fib.call(..)` resolve by auto-deref. That needs
`Env` constructible for the fiber's whole body life, but the landed
resume machinery gives the coroutine body NO process access at any
point (resolution is entirely scheduler-side; the coroutine only
speaks the ambient channel). An owned `Env` is therefore not
expressible on the landed seam, so inc 5 takes 03's OWN documented
fallback: the receive verbs live directly on `Fiber` as per-verb shims,
and the VM-EFFECT surface (`send`, `call`, `eval`, `monitor`, timers,
`self_pid`) rides a follow-up increment once the fiber's
capability-backed effect route (a HostOp sender captured at spawn, like
the tokio hosts) is wired. Tracked in `known-issues.md`.

## What this crate is NOT

- Not the async/thread tiers (dreamvm-host-runtime `process_tier`):
  those never touch the native-await seam (03 "who may suspend").
- Not a general green-thread library: fibers exist to BE BEAM
  processes; the API gives no ambient spawn, no detached fibers.
- Not a public-stability surface yet: experimental tier, ships
  behind the SDK's experimental re-export banner.
