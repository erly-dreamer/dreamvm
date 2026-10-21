# Rustler resource finalization and process-down callbacks

Status: Current.

This note fixes the ownership and scheduling model for Rustler-compatible
resource destructors and process-down callbacks. It is an implementation
boundary, not a second native resource API. DREAM-native code continues to use
`dreamvm_resources::Resource`; the machinery below exists only for Rustler's
`ResourceArc`.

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

Rustler also lets one resource independently monitor any number of live local
processes. Every successful `ResourceArc::monitor` call mints a distinct opaque
token, even when another monitor already names the same process. Target exit
runs borrowed `Resource::down(&self, env, pid, monitor)` callback work; it does
not close or destroy the resource. `demonitor` removes only the exact token
created by that allocation. Final resource destruction silently removes its
remaining monitors.

## Ownership and queue bound

`NativeResourceDomain` owns one auxiliary callback queue for one VM. An
allocation that will need scheduler finalization reserves one queue permit
before it becomes observable. That permit travels with the allocation and
guarantees that the final owner can always hand the payload to the queue
without allocating capacity or reporting a late failure from `Drop`. Every
active resource monitor reserves one permit before its token becomes
observable; target exit transfers that reservation to its down job.

The shared bound is 1,048,576 and limits outstanding finalizable allocations
plus active or queued monitors, not merely the momentarily queued jobs.
Allocation or monitor registration returns its normal high-level failure when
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
capability and reject allocation. A down callback retains the exact allocation
lease that existed when its monitor was created; purge therefore does not
retarget the callback to a replacement generation.

## Resource-selected binary ownership

A resource-backed binary is another owner of the existing immutable
`NativeResourceArc` allocation, not a second resource allocation and not a
borrowed pointer with an independently managed lifetime. The resource layer
accepts a higher-ranked selector,
`for<'a> FnOnce(&'a T) -> &'a [u8]`, and safely yokes its result to the exact
closed allocation manifest. This contract permits a field, an interior window,
an empty window, or static bytes. It rejects a closure that returns a slice
from unrelated captured local storage.

The private `NativeResourceBinaryLease` is the term layer's closed binary
contract. It stores no callback or general byte-provider surface. The initial
term retains it even for zero-length and small windows; large derived windows
and unaligned repacks continue to share it, while small derived values follow
the term layer's OTP copy threshold. Querying an owned binary recovers the
exact allocation, including its stable reference and old generation lease.
There is no second `Drop`, destructor callback, close state, or VM lookup:
release of the final binary lease follows the ordinary resource finalizer path
exactly once.

Selector execution is a native boundary. A panic is caught before a binary
term becomes observable, its panic payload is quarantined, and the temporary
allocation clone is released. The resource substrate carries an explicit
selected-window retained byte size into the term layer but does not choose the
Rustler-facing `referenced_byte_size` policy. Nor does it grant an `Env`
capability. Those are responsibilities of the compatibility shim that exposes
the user-facing operation.

## Monitor race contract

The VM's shared live-pid set and resource domain establish one registration
linearization point. Exit removes a pid from the live set before claiming its
resource monitors. Registration holds the resource-domain state while checking
that same live set. It therefore either rejects a target already known dead or
publishes a monitor that a later exit must find.

Demonitor, target exit, and final allocation release race for the same monitor:

- demonitor wins by removing the exact token, so no callback runs;
- exit wins by upgrading the monitor's weak allocation owner into a strong
  queued job, so final destruction cannot pass the borrowed callback; or
- allocation release wins by canceling the weak monitor before destruction, so
  no callback runs.

Tokens contain a process-wide unique operational serial. They are copyable and
dropping a token is inert. The registry is bound to the runtime's canonical
`VmIdentityDomain` and checks the exact allocation, so a token from another VM,
resource domain, or allocation cannot demonitor this resource. The serial is
monitor identity, not a second VM-identity mechanism. This registry is
intentionally independent of
DREAM-native `ResourceOwner`, whose single transferable owner and
cleanup-before-close contract do not model Rustler's many non-owning monitors.

## Lifecycle and failure policy

Admission and queue state share one mutex and move monotonically through:

`Unattached -> Running -> Stopping -> Stopped`.

Scheduler attachment starts the running state. Entering `Stopping` rejects new
allocations and monitors, cancels unclaimed monitors, but continues to accept
final releases for allocations that already hold permits and drains down jobs
already claimed by exit. The final scheduler detach waits for sibling
acknowledgement and empties the queue before `Stopped`. An abnormal teardown
that can no longer run callbacks performs the payload's ordinary Rust `Drop`
under panic containment and discards queued down jobs; it never invokes user
callbacks on an arbitrary host thread. A release after `Stopped` follows the
same ordinary-`Drop` fallback.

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
callback allocation admission. Monitor coverage must include live/dead and
foreign targets, independent same-target tokens, exact callback pid/token,
repeated and cross-resource/VM demonitor, resource destruction, purge,
shutdown, sibling-scheduler exit, and demonitor/exit/final-release races. A
stock-Rustler versus DREAM-shim example protects the custom-destructor
contract. The linked application consumer adds same-source resource monitor
multiplicity, exact-token demonitor, retained-generation callbacks and
final-owner cancellation. Its real BEAM control checks callback ordering and
once-only messages against stock Rustler and pinned OTP. Broader resource
race, shutdown and callback-admission laws remain in the focused DREAM tests;
these selected oracle cases do not certify every combination.
