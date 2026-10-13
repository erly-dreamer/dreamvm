# Convergence counter rules

Normative observation rules for the structural counters named in
[the convergence plan](../../plans/rust-beam-process-convergence.md) and
required by [ADR 0045](../../decisions/0045-rust-and-beam-execution-share-one-process.md).

These rules are declared BEFORE any production counter exists, so a counter
cannot be added with semantics chosen to make a particular packet look
conclusive. Adding a counter means naming its class here first.

## What a counter is

A counter is a monotonically non-decreasing count of a named structural event
in the VM: an apply attempt, a parent publication, a mailbox admission, a lease
acquisition, a helper process admission. It is not a duration, a rate, a
percentage, or a derived ratio.

Counters are load-agnostic by construction. A counter's value must be
identical for the same logical work regardless of how many schedulers ran, how
contended the host was, or how the work interleaved with other processes. A
quantity that changes under load is a measurement, not a counter, and belongs
in the performance packet with its host conditions recorded.

## Classes

Every counter belongs to exactly one class, declared where it is defined.

- **Attempt**: an operation was requested. Incremented before any decision.
- **Refusal**: an operation was rejected before it took effect.
- **Effect**: an operation took effect.
- **Terminal**: an operation reached one of its final states.
- **Live**: a resource currently held. This is the only class that may
  decrease, and only by an explicit release.

A conservation equation may only relate counters within one operation's
attempt, refusal, effect, terminal and live set. An equation spanning two
operations is a coincidence, not an invariant.

## Reset

- Counters begin at zero when their owning VM is created.
- There is no runtime reset verb. A packet that needs a fresh baseline creates
  a fresh VM.
- A counter is never reset by a process exit, a code reload, a scheduler
  rebalance, a migration, or a garbage collection. Those are events a counter
  may count, never events that clear one.
- Reading a counter never mutates it.

The absence of a reset verb is deliberate: a reset makes every conservation
equation depend on when the reset landed relative to in-flight operations, and
an in-flight operation is exactly the case the equations exist to check.

## Readiness

A counter is READY to read when both hold:

1. its owning VM has completed boot, so the boot-time operations it counts are
   already reflected; and
2. the packet's declared logical work has reached its terminal snapshot (below).

A read before readiness is inconclusive, not zero. A packet that reads early
must say so and cannot use the value in an equation.

Counters observed from outside the VM are read through the same introspection
lease as any other process state. A numeric scheduler home and a pending
message count are not counter authority.

## Terminal snapshot

A terminal snapshot is the single point at which a packet reads every counter
it will relate, taken when:

- every process the packet created has reached a terminal (exited, or was
  never started); and
- every host effect the packet issued has reached a terminal (applied,
  cancelled, or process-terminal).

Conservation equations are evaluated ONLY against a terminal snapshot. Reading
the same counters mid-flight is legitimate for diagnosis and never for a
conservation claim, because an operation between its attempt and its terminal
is deliberately unaccounted in exactly one equation.

Two counters read at two different snapshots may not appear in one equation.

## Aggregation

- Per-scheduler and per-process counters aggregate by SUM into a VM total.
- A VM total is the only aggregate a conservation equation may use.
- Aggregation is exact, never sampled and never approximate.
- A counter that cannot be summed exactly (because its increments are
  scheduler-local and its reads are not synchronised against them) is not a
  counter under these rules and must be redesigned before it is added.
- Aggregating across VMs is not defined. A packet comparing two VMs compares
  two independent totals.

## Saturation

- Counters use saturating arithmetic. A counter at its maximum stays there and
  never wraps.
- Saturation is STICKY: once a counter saturates, the VM records that fact
  permanently, and no subsequent read of that counter is exact.
- A saturated counter makes every equation it appears in explicitly
  INCONCLUSIVE. The equation does not fail and does not pass; the packet
  reports it as inconclusive and names the saturated counter.
- Inconclusiveness propagates: a packet whose conclusion depends on an
  inconclusive equation is itself inconclusive, whatever its other rows show.
- A saturated counter is never repaired by a reset, because there is no reset.
  The packet reruns against a fresh VM with smaller logical work.

Saturation is expected to be unreachable in practice. It is specified anyway so
that the unreachable case has a defined answer rather than a wrapped value that
silently satisfies an equation.

## Feature gating and cost

- Counters are behind a per-crate Cargo feature, default off.
- With the feature off, an ordinary production build performs no material
  common-path work for observation. "Material" means measurable on the
  benchmark the counter's own package uses; a claim that observation is free
  needs that measurement, not an assertion.
- With the feature on, counter cost is itself part of the packet's declared
  conditions. A packet may not compare a counter-on run against a counter-off
  run and attribute the difference to anything else.

## What a counter cannot do

- A counter cannot select an authority change on its own. It shows that work
  was or was not performed; whether that is better is a separate judgment
  against the current code, per `docs/stewardship/performance.md`.
- A counter cannot substitute for a semantic fixture. "Zero helper admissions"
  is necessary for process-owned apply and not sufficient: the pinned-OTP
  fixtures decide whether the semantics are right.
- A counter cannot be renamed to satisfy an equation. If cold lazy-state setup
  and helper admission both increment one counter, the equation is wrong and
  the counters split.
