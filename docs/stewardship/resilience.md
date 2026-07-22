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
- a resource poisoned during mutation is unavailable to later callers; and
- resource destruction cannot unwind through the collector or close path.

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
that wait—receive, send with backpressure, accept, or a database query—return a
`BifReturn::Trap` and resume through the scheduler. Every trap must define
completion, cancellation, owner exit, and late-result behaviour.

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
Make ownership explicit and test cross-scheduler handoff, cancellation, and
shutdown.

Use loom for small concurrent primitives whose meaningful interleavings fit a
model test. Keep the model focused on the owned state machine rather than booting
the VM. Stress and differential tests still cover the integrated scheduler;
loom complements them and does not replace them.

## Review through user journeys

Internal substrate changes can alter application behaviour without changing a
public type. Apply the [user-journey smoke test](../process/smoke-test-discipline.md):
consider an application using the process model, an embedder controlling VM
lifecycle, and an operator diagnosing a failure.
