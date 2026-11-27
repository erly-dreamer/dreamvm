# Resilience

DREAM treats malformed input and expected runtime failure as data. Panics are
reserved for broken internal invariants. The goal is a useful error or a normal
BEAM process exit while the rest of the VM remains healthy.

The [trust model](trust-model.md) separately defines which inputs may be
hostile. Resilience does not turn the in-process VM into a security boundary.

## Errors at boundaries

Parsers, loaders, configuration, and public Rust APIs return typed errors for
failures caused by their inputs. Diagnostics should identify the operation and
the relevant field, chunk, path, or protocol state. Foundation crates return
errors rather than logging them; the application or CLI decides how to present
them.

At the Rust/BEAM boundary, a Rust error is translated into the Erlang exception
class and reason required by OTP. For example, an invalid BIF argument raises
`error:badarg`; it does not return `{error, badarg}`. Translation points should
be explicit and differential-tested because an exception class, reason, and
stack trace are observable BEAM behaviour.

## Process failure and VM failure

An Erlang `error`, `exit`, or `throw` belongs to the process model. It follows
OTP rules for catching, links, monitors, and termination. Resource limits also
end the affected operation or process using the documented BEAM reason.

A panic while executing valid bytecode, corrupt runtime state, or starvation
caused by broken reduction accounting is a DREAM bug. Do not hide such an
invariant failure behind a generic user error.

Hard limits on heaps, queues, atoms, trap admission, and encoded sizes provide
bounded, testable failure modes. They are correctness backstops rather than
hostile-tenant quotas; document the unit being limited and the exact failure
seen by Rust and BEAM callers.

## Native panics

Native code can panic. When the build uses unwinding, DREAM contains a panic at
the BIF, Rust-process, supervised-task, and resource-destruction boundaries:

- a BIF or Rust-process panic becomes a process-level `rust_panic` failure;
- a Rust-process message is bounded before it is copied into exit signals;
- a supervised host task reports its panic instead of losing it with a dropped
  join handle;
- a resource poisoned during mutation is unavailable to later callers, through
  a typed error rather than a second panic; and
- resource destruction cannot unwind through the collector or close path.

## Mutex poisoning

Containment decides how a poisoned lock is answered. A contained panic can
happen while a scheduler holds any shared lock, so every later acquisition of
that lock is on the contained panic's path. Resolving one with `unwrap` or
`expect` re-raises it on whatever thread arrives next, often a scheduler or
reactor thread outside any `catch_unwind`, which turns one process-level
`rust_panic` into a permanent VM-wide failure. **Never resolve a poisoned lock
by panicking.** The two admissible answers are decided by what the critical
section can do to the guarded value:

- **The critical section only performs plain container operations** on the
  guarded value: push, pop, take, insert, remove, retain, read or assign a
  scalar. A panic then either completed the operation or never started it, so
  the value still satisfies its own invariants and poison carries no
  information. Recover with `.unwrap_or_else(std::sync::PoisonError::into_inner)`
  and continue. This is the case for the queues, inboxes, registries, and
  settings cells in `dreamvm-resources`.
- **The critical section runs caller-supplied or otherwise arbitrary code**
  that can leave the value half-built or torn. Poison is then real
  information, and the operation surfaces a typed error: `Resource<T>` reports
  `ResourceError::Poisoned` from `with_value` and `with_value_mut`, and
  `is_closed` reports the resource dead.

The first bullet is a claim about the code, so keep it true. A critical section
that must consult a caller predicate decides against the intact value first and
mutates afterwards, rather than taking the container apart and asking as it
goes; a section that validates an internal invariant checks every condition
before applying any of its mutations. Both keep the state a recovered guard
hands back identical to the pre-call state.

An invariant check inside a critical section is still governed by
[`unwrap` and `panic!`](#unwrap-and-panic) below: `panic!` for an impossible
state caused by a DREAM programming error is correct there, and poison recovery
is what keeps that panic contained to the process that caused it.

Caught dispatch panics, including a dirty BIF panic joined from its generated
worker boundary, do not run the daemon's fatal-crash reporting path. A genuine
uncaught worker or unmanaged-thread panic still does. An abort cannot be
contained, so host startup must reject an incompatible panic strategy where
containment is promised.

Containment is not recovery from arbitrary unsafe code. A native component that
violates memory safety can compromise the whole process.

## Async work must not block a scheduler

Do not call `tokio::runtime::Handle::block_on` from a BIF body. It blocks the
scheduler thread and stalls unrelated BEAM processes.

Use the synchronous standard-library operation when the syscall is actually
synchronous, such as querying an address or closing an owned socket. Operations
that wait (receive, send with backpressure, accept, or a database query) return
`BifRet` via `trap_to` or the runtime's caller suspension path and resume
through the scheduler. Every trap or suspension must define completion,
cancellation, owner exit, and late-result behaviour.

Exercise those outcomes where a change introduces or moves the reachable trap
or ownership boundary. A leaf that delegates to an unchanged, already-tested
state machine does not need a duplicate copy of every cancellation, shutdown,
and stress scenario. It still needs focused evidence for any new translation or
rooting contract, and replacing an internal runtime path needs integrated
coverage of the lifecycle paths it changes.

## `unwrap` and `panic!`

An `unwrap` is reasonable after a nearby check establishes an invariant the
type system cannot express, and in tests where failure should stop the test. It
is not appropriate for bytecode, CLI arguments, configuration, network data,
or another user-controlled boundary.

Use `panic!` for an impossible state caused by a DREAM programming error. Use a
typed error or BEAM exception for an operation that can fail during ordinary
use.

## Concurrent state

Every shared runtime structure must remain correct with at least two scheduler
owners. A global pending trap, process-wide current pid, or unqualified
thread-local registry can silently reintroduce a single-scheduler assumption.
Make ownership explicit. When a change introduces or moves shared ownership,
test the applicable cross-scheduler handoff, cancellation, and shutdown paths
at that boundary; do not reproduce the whole lifecycle matrix for an internal
leaf that cannot alter those paths.

Use loom for small concurrent primitives whose meaningful interleavings fit a
model test. Keep the model focused on the owned state machine rather than booting
the VM. Stress and differential tests still cover the integrated scheduler;
loom complements them and does not replace them.

## Review through user journeys

Internal substrate changes can alter application behaviour without changing a
public type. Apply a user-journey smoke check: consider an application using
the process model, an embedder controlling VM lifecycle, and an operator
diagnosing a failure.

This is a review lens, not a demand for three new journey tests for every
internal edit. Reuse an existing journey when it crosses the changed reachable
boundary, and add one when a new user-visible failure or lifecycle path would
otherwise have no integrated evidence.
