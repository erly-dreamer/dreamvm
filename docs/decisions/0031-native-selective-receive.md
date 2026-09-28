# 0031: Native selective receive (`AwaitMailbox`)

Status: Accepted (implemented with increment A5)
Date: 2026-07-11

Relates to: ADR 0029 (the v0.8 interop architecture: this is
companion ADR 4 of its four), ADR 0025 (the native-call boundary that
owns the `NativeOutcome` protocol), ADR 0030 (the exit-interrupt seam
this reuses). Implements `docs/design/native/native-boundary-substrate.md`
Part 3.2 (the reserved `AwaitMailbox` variant) and corrects its
mechanism paragraph.

## Context

`NativeOutcome::AwaitMailbox` shipped as a RESERVED, uninhabited variant
in NIF-1 (an empty `AwaitReserved` payload, discharged with
`match reserved {}`): the one new VM seam v0.8's Rust<->BEAM interop layer
needs so an in-scheduler native call can park its BEAM caller awaiting a
mailbox message. The original design expected this to sit beneath a
`CanSuspend` `Env`; ADR 0029's 2026-07-13 amendment records why the shipped
resumable author API is `Fiber` instead.
The wake plumbing (`Process::wake_eligible()` + the `trap_wants_mailbox`
bit) already shipped; the selective-receive IMPLEMENTATION was A5.

The substrate doc's original sketch said the await "is `Trap(future)`
where the future's per-slot poll scans the inbox." That cannot be
literal: a `Trap` future is `Send + 'static` (`NativeOutcome::Trap`'s
bound) and cannot borrow the process's `Inbox`, which the table owns and
`resume_completed_traps` polls under a `&mut proc` borrow.

The consumers are gen-call (one shared reply and monitor ref), standalone
monitors, and timers. Each watches a reference at a fixed tuple position. None
needs a general predicate, and running a user closure in the scheduler's inbox
path would be a soundness and fairness hazard.

## Decision

**The await is state on the process, not a boxed future.** `MailboxAwait`
carries its watched refs, deadline, result policy, and protocol cleanup. The
compiler surfaces every dispatch site that must either reject or park an
`AwaitMailbox`. Matching uses reference equality at fixed tuple positions:
element 0 of a 2-tuple
(`{Ref, Reply}`), element 1 of a 3-or-more-tuple (`{'DOWN', Ref, ..}`,
`{timeout, Ref, ..}`). No user predicate runs in the inbox path.

**One shared gen_call ref.** The same `Mref` identifies the server monitor,
the reply tag, and a possible `DOWN` message, matching OTP's gen-call
protocol. A single call therefore watches that ref once. `SmallVec<[Ref; 2]>`
keeps small reference sets inline while still supporting multi-call. A general
predicate-based receive remains outside this scheduler path; it would need a
different fairness and execution contract.

**Mechanism, per the shipped seams:**

- On `AwaitMailbox`, the dispatcher installs `Process::mailbox_await`
  (the spec + a scan WATERMARK + a `removals` snapshot + `timed_out` + the
  armed `AwaitTimeout` ref), arms an `AwaitTimeout` wheel entry when the
  spec carries a deadline, sets `trap_wants_mailbox`, and re-enqueues the
  process Runnable (via `InterpError::AwaitingMailbox`) so slot-entry
  resolution runs once immediately (covering an already-queued match).
- **Resolution at slot entry** (`Process::resolve_mailbox_await`, the same
  point the dispatch loop drains a pending exception): drain signals first
  (a monitor DOWN / trapped EXIT becomes a matchable message; an untrapped
  abnormal exit propagates, terminating the awaiter: link/monitor death
  reaches native code), then scan from the watermark (a full re-scan first
  if the `removals` counter moved). A match, timeout, or observable pending
  exit produces the raw `{ok, Msg}`, `timeout`, or `interrupted` result. A
  `MailboxAwait::resume` policy instead invokes its single-use callback with
  `Message`, `TimedOut`, or `Interrupted` and installs the callback's returned
  term or exception. Monitor and alias cleanup runs before either result is
  exposed. A genuine spurious wake re-parks `TrapWaiting` via
  `InterpError::MailboxAwaitContinue`, burning no slot body.
- **Observable-exit interrupt (promptness, extends ADR 0030 to this seam).**
  Inhabiting `trap_wants_mailbox` makes `classify_exit_signal`'s trap arm
  (`wake_eligible`-gated) LIVE for a mailbox-awaiting survivor: a `trap_exit`
  awaiter's abnormal EXIT converts to a buffered `{'EXIT', ..}` message that
  `take_matching` never ref-matches, so an `infinity` await would otherwise
  re-park FOREVER with the exit unread. The resolution probes
  `has_pending_observable_exit()` BEFORE draining (an O(1) signal-count read):
  a non-trap survivor dies in the signal drain; a `trap_exit` survivor resolves
  `interrupted` (leaving the `{'EXIT', ..}` buffered for the native code to
  drain), so it observes the exit and can shut down. A watched match still
  WINS over a concurrent exit. All exit routes, local `exit_process` and dist
  `DOP_EXIT` (`router.rs`), ENQUEUE a `Signal::Exit` (verified: no
  direct-`{'EXIT', ..}`-message path exists), so the pre-drain signal probe
  catches every route; no post-drain message scan is needed.
- The scan (`Inbox::take_matching`, a sibling of `try_receive`) removes the
  match via the existing `remove_entry` and never REPOSITIONS `save_ptr`,
  so a plain selective receive in progress keeps its position. The
  watermark lives on the await state (outside the Inbox, so `remove_entry`'s
  shift-adjust does not reach it); the `removals` counter forces a
  conservative full re-scan on any concurrent removal.
- **Waking rides the shipped machinery**: `trap_wants_mailbox` is already in
  `wake_eligible()`, the predicate at the mailbox / signal / monitor / link /
  timer wake sites: no new wake site. `DeliveryKind::AwaitTimeout` (a new
  wheel kind) fires no message; at expiry it sets the state's `timed_out`
  flag under a STALE-REF GUARD (only when the still-parked await carries that
  exact ref), so a resolved await's late-firing wheel entry no-ops.
  Cancellation is LAZY via that guard (the wheel's own lazy-deletion model),
  not an active cancel-on-origin.
- **Exit-interrupt symmetry (ADR 0030)**: `interrupt_trap_with_exit_signal`
  gains a mailbox arm symmetric with its `pending_trap` arm: a queued match
  delivers `{ok, Msg}`, otherwise the await is abandoned with `X[0] =
  interrupted` (the documented A5-internal cancellation shape).

`AwaitMailbox` is never BEAM-observable: BEAM has no native selective
receive, and the messages `take_matching` removes are exactly those the
equivalent Erlang `receive` would consume, so the differential suites are
untouched.

## Consequences

- `NativeOutcome` never takes a breaking change for this tier: the
  reserved variant is now inhabited, as designed. `MailboxAwait` is boxed
  where it rides `InterpError` (the `result_large_err` budget), and
  `Process::mailbox_await` is `Option<Box<MailboxAwaitState>>` (an 8-byte
  hot-record slot, the state allocated only when a rare await parks).
- The kill-storm gate is GREEN (`dreamvm-sched/tests/mailbox_await.rs`): an
  await resumed by (a) a monitor DOWN, (b) a linked abnormal EXIT, covering
  both the non-trap route (terminates the awaiter) and the `trap_exit` route
  (resolves `interrupted`, proving no re-park-forever), (c) its own
  `AwaitTimeout`, and (d) a plain watched send, plus the spurious-wake
  re-park, the stale-timeout-inert, and the unit-level `take_matching`
  proofs (save_ptr-undisturbed, watermark,
  wrapped-non-watched-ref non-interference) in
  `dreamvm-process/src/inbox.rs`.
- The typed gen-call wire and service reply are exercised by
  `dreamvm-host-runtime/tests/typed_gen_server_roundtrip.rs`. The selected
  mailbox-await recipe's reply, monitor cleanup, deadline, interruption, and
  moving-collection behavior are exercised by the real-BEAM
  `dreamvm-sched/tests/dreamvm_native_get_state_mailbox_oracle.rs`.
- The native-boundary reference describes the shipped shape: state on
  `Process`, with `Inbox` in `crates/dreamvm-process/src/inbox.rs`.
- The JIT `bif` shims deopt to the interpreter on an `AwaitMailbox` return,
  like `Trap` (a JIT'd shim cannot carry the await state across the C ABI);
  structurally unreachable through real bytecode, defense-in-depth per
  `resilience.md`.
