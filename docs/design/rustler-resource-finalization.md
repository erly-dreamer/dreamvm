# Rustler resource finalization

This note fixes the ownership and scheduling model for Rustler-compatible
resource destructors. It is an implementation boundary, not a second native
resource API. DREAM-native code continues to use `dreamvm_resources::Resource`;
the machinery below exists only for Rustler's `ResourceArc`.

## Reference behaviour

Rustler 0.37.4 asks ERTS to install a resource destructor whenever a type has
an explicit `Resource::destructor(self, env)` callback or Rust reports that its
payload needs `Drop`. OTP 29 runs that destructor as scheduler auxiliary work,
using a fresh no-process NIF environment. The callback is therefore not the
process which released the last term reference, even when that release happened
while that process was running.

DREAM follows those two observable rules:

- the final owner transfers a non-trivial payload to its VM's scheduler-owned
  finalizer queue; and
- an explicit Rustler destructor receives a fresh, non-escapable,
  process-independent environment.

Callback-free payloads for which `needs_drop::<T>()` is false remain a direct
`Arc` deallocation. They do not enter the queue.

## Ownership and queue bound

`NativeResourceDomain` owns one queue for one VM. An allocation that will need
scheduler finalization reserves one queue permit before it becomes observable.
That permit travels with the allocation and guarantees that the final owner can
always hand the payload to the queue without allocating capacity or reporting a
late failure from `Drop`.

The bound is 1,048,576 and limits outstanding finalizable allocations, not
merely the momentarily queued jobs. Allocation returns an explicit error when
no permit or queue storage is available. The high ceiling makes the mechanism
a correctness bound rather than an ordinary tuning quota, and the public
resource guide names the exact limit and failure. It is not used for
DREAM-native resources.

The queue drains a bounded batch on each scheduler auxiliary pass. Pending state
is sticky until the queue is empty. A remaining backlog re-notifies a scheduler,
and the scheduler's fast-resume, park, idle, drained, and shutdown decisions all
treat pending finalizers as work.

## Callback authority

The callback environment can:

- intern and look up atoms in the exact VM;
- mint references in that VM;
- decode ETF using that VM's atom and active-code policy;
- canonicalize, inspect, and resolve local process identities; and
- send to a live local process with an undefined sender and sequence token.

It has no caller pid, timeslice budget, `ProcessTable`, general `EnvOps`, or
ambient-current-VM lookup. Callback send has no sender process and emits no
sender trace event. This is a purpose-specific no-process send path, not the
ordinary NIF-call `enif_send` path.

Resource allocation from a callback is allowed only through the callback job's
retained exact module-generation lease while that generation remains searchable
and the VM domain remains running. Purge, replacement, and shutdown mask that
capability and reject allocation.

## Lifecycle and failure policy

Admission and queue state share one mutex and move monotonically through:

`Unattached -> Running -> Stopping -> Stopped`.

Scheduler attachment starts the running state. Entering `Stopping` rejects new
allocations but continues to accept final releases for allocations that already
hold permits. The final scheduler detach waits for sibling acknowledgement and
empties the queue before `Stopped`. An abnormal teardown that can no longer run
callbacks performs the payload's ordinary Rust `Drop` under panic containment;
it never invokes user callbacks on an arbitrary host thread. A release after
`Stopped` follows the same ordinary-`Drop` fallback.

The explicit callback consumes `T` exactly once. Ordinary Rust `Drop` follows
the callback, including when the callback panics. A callback panic and an
ordinary `Drop` panic are each contained at the native boundary. Safe Rust
cannot promise recovery when both panic during the same unwind; DREAM does not
claim otherwise.

## Test obligations

Coverage must demonstrate final-owner ordering through Rust and BEAM term
owners, Drop-only scheduling, callback panic containment, exactly-once ordinary
Drop, purged old generations, dirty or host-thread final releases, two isolated
VMs, idle and parked scheduler wakeup, shutdown draining, callback send, and
callback allocation admission. A stock-Rustler versus DREAM-shim example is the
behavioural oracle for the user-visible callback contract.
