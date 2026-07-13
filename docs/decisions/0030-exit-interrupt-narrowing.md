# 0030: Exit-interrupt narrowing (poll-once-before-abandon)

Status: Accepted (implemented with increment A2)
Date: 2026-07-11

Amended 2026-07-13: pending trapped LINKED exits no longer abandon ordinary
I/O traps. Fatal exits still interrupt, and the prompt-shutdown deviation is
retained for direct `exit/2` only. OTP preserves the linked signal behind the
in-flight operation. Interrupting it broke that ordering in `mod_esi`: the
callback's normal linked EXIT abandoned its parent's body send, the HTTP layer
observed `{error, closed}`, and it closed before sending the final chunk.

Relates to: ADR 0029 (the v0.8 interop architecture -- this is
companion ADR 3 of its four), ADR 0025 (the native-call boundary that
owns the trap seam). Amends the exit-during-trap behavior described under
"Exit signals while trapped" in `docs/design/native-boundary-substrate.md`.

## Context

A `TrapWaiting` process is parked on an async-I/O trap future. When an
observable exit signal lands, the shipped (pre-A2) seam
unconditionally abandoned the future and resumed the process with
`{error, closed}` -- even when the underlying op had ALREADY COMPLETED
and its real result was sitting in the future, one poll away. The
deviation note justifying this cited OTP's dirty-NIF behavior but was
imprecise about breadth.

The OTP-29.0 comparison, source-verified per class:

1. **Dirty NIFs** (`erl_nif.c` `erts_call_dirty_nif`): always run to
   completion; a `trap_exit` survivor receives the real result via the
   `dirty_nif_finalizer` schedule; an exiting process's result is
   discarded.
2. **Yielding BIF continuations** (`erl_process.c`
   `erts_proc_sig_handle_incoming` at schedule-in): a survivor's exit
   converts to a message; the continuation resumes and completes with
   the real result.
3. **Message-driven blocking I/O** (`prim_inet.erl` `accept0`, a
   selective receive on `{inet_async, L, Ref, ..}`): OTP never
   interrupts it. A survivor's `{'EXIT',..}` sits unmatched in the
   mailbox while the op blocks, indefinitely.

So for classes 1-2, pre-A2 DREAM withheld a result OTP would deliver.
For class 3, OTP delivers nothing at all -- DREAM's interruption is
reaching a blocked op stock OTP cannot reach.

## Decision

`interrupt_trap_with_exit_signal` polls the trap future ONCE (noop
waker, under the #47 arena discipline) before deciding:

- **`Ready(Ok(term))`** -> the process resumes with the op's REAL
  result, homed through the shared `resolve_ready_trap` tail (the same
  code path as an ordinary trap resume). OTP-faithful for classes 1-2.
- **`Ready(Err(exc))`** -> the real exception is injected, exactly as
  an ordinary trap resume would.
- **`Pending` after a fatal or direct exit** -> the future is dropped
  (cancelling the I/O task) and
  the process resumes with `{error, closed}`. This is the RETAINED
  deviation, now narrowed to still-pending ops only, and justified by
  promptness: a supervisor `exit(Pid, shutdown)` must reach a process
  blocked in `gen_tcp:accept infinity` (class 3, where OTP's own
  behavior is an uninterruptible block and supervisors fall back to
  the shutdown-timeout kill).

A trapped LINKED exit does not enter this poll-once path. It remains queued
until the I/O trap resolves, matching OTP and preserving message / linked-exit
order from the sender.

The shared `resolve_ready_trap` helper is the single trap-resolution
tail for both `resume_completed_traps` and the interrupt path -- one
homing discipline, two callers. (A5's AwaitMailbox resolution uses the
same tail.)

`Scheduler::wake_for_signal` (the test seam mirroring
`erts_proc_sig_handle_incoming`'s wake) gains the production drain's
`TrapWaiting` arm: before this it silently no-oped for trap-parked
targets, which made the interrupt path untestable from integration
tests.

## Consequences

- The completed-op window is OTP-faithful: no real result is ever
  clobbered by `{error, closed}` again. Gate tests:
  `exit_interrupt_delivers_completed_trap_result`,
  `exit_interrupt_delivers_completed_trap_exception`,
  `exit_interrupt_abandons_pending_trap_with_error_closed`
  (`dreamvm-sched/tests/async_bif_trap.rs`).
- The `{error, closed}` abandon remains excluded from the differential
  suites and is documented per operation class in the native-boundary
  reference.
- Native code written against the v0.8 interop layer observes the same
  contract: a suspend verb interrupted by an exit delivers the real
  result if the op completed, a typed cancellation error otherwise.
