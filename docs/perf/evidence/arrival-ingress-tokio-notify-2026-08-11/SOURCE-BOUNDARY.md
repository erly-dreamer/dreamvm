# Tokio NoticeTransport source boundary

## Scope

This safe external packet measures candidate A over the exact Tokio 1.52.3
`Notify` used by the workspace. It is not a production dependency, runtime
selector, alternate ingress owner, or candidate tournament. Candidate B is
absent.

The copied candidate-A cohort retains the accepted route, ingress, frontier,
reservation, batch, wake-claim, notice-pin, movement, close, reuse, and payload
conservation mechanics. The sole physical substitution is the notice prompt:
each home lane holds its typed queue under a standard mutex and clones the
`Arc<Notify>` already owned by that scheduler. The queue is the durable work
predicate. `Notify` is a coalescible prompt and never an entry count or
authority.

## Tokio law under test

Tokio 1.52.3 stores at most one `notify_one` permit and wakes one waiter in
FIFO order. The sole owner waiter enables its `Notified` future before checking
the lane predicate. Posting reserves and pushes the move-only typed notice,
releases the lane lock, and calls `notify_one`. A shared wake for another
scheduler source can cause a spurious loop iteration but cannot create or
remove a typed notice.

Before-enqueue failure returns the notice. Failure after transfer leaves the
original notice queued; the armed `WakeClaim` drop posts a duplicate prompt
and notifies. Exact cell, route, and wake stamps make duplicate prompts inert
after one owner applies the accepted payload.

Each queued notice owns its old cell pin. Cells never own the transport, so no
strong reference cycle exists. Shutdown is valid only after every cell is
terminal. With the VM root retained, it closes and takes each lane, releases
the lane lock, notifies the sole home waiter, and returns typed batches for
classification outside every lane lock. Only then may the root be dropped.

The pristine N=1 benchmark branches before runtime, `Notify`, `Cell`, `Arc`,
or transport construction. The installed N=1 row is explicitly an external-
ingress control rather than the ordinary owner-local path.

## Exact omissions

This packet can close Tokio feasibility, cancellation, shared-wake, density,
and cost uncertainty only. It does not prove or implement:

- the process-layer to scheduler-layer `Drop` authority join;
- real mailbox fold, OTP signal effects, or sender-path transfer fences;
- `ResidentStore`, `RunLease`, or one queue-membership authority;
- owner-batch panic recovery while a real resident is leased;
- PID-directory `Weak` tombstone integration;
- Rust-host or fiber attachment authority; or
- production movement, close, shutdown, or adoption.

Those obligations remain one atomic C3 production switch. The earlier scoped
candidate-A Loom evidence remains the concurrency proof for the cohort locks.
This packet does not claim Loom coverage inside Tokio `Notify`; it binds exact
Tokio source semantics to deterministic and real-thread tests.
