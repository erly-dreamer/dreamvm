# dreamvm-timer

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-timer` provides the deadline-ordered timer store used by DREAM's
process runtime. It owns one-shot timer registration, lookup, cancellation,
and expiry ordering. It does not deliver messages or wake processes.

The crate also provides the process-wide monotonic clock used by timer BIFs
and scheduler expiry. Sharing one epoch matters for absolute timers: a deadline
computed with `erlang:monotonic_time(millisecond)` must be compared against the
same clock when the timer wheel is polled.

## Public contract

`TimerWheel` is a sans-I/O data structure. Its caller supplies monotonic
millisecond timestamps and detached destination and payload terms.

- `start` registers a relative one-shot timer and returns a fresh `ErlRef`.
- `start_abs` registers an absolute monotonic deadline.
- `start_with_ref` registers a relative timer under a caller-supplied ref. A
  later registration with the same ref replaces the earlier registration;
  stale heap slots cannot fire or remove the replacement.
- `read` returns the remaining milliseconds without changing the timer.
- `cancel` removes a live timer and returns its remaining milliseconds.
- `expire` removes all due timers in deadline order and returns `FiredTimer`
  values for the process runtime to handle.
- `next_deadline` returns the next live deadline and removes leading stale
  heap slots.
- `peek_earliest_deadline` is an immutable, constant-time conservative peek.
  It may observe a cancelled or superseded slot until that slot is swept.

Relative deadlines use saturating `u64` addition. The BEAM BIF layer applies
OTP's narrower monotonic-time bounds before it calls the wheel, so an invalid
BEAM timeout raises `badarg` rather than becoming a clamped timer.

Destinations and payloads enter as `OffHeapTerm`. Timers outlive the process
heap slot that armed them, so accepting raw arena-backed terms here would make
it possible to retain reclaimed memory. `FiredTimer` returns ordinary `Term`
values after that detached storage has served its purpose.

## Delivery kinds

`DeliveryKind` tells `dreamvm-process` how to handle an expired timer:

- `Wrapped` delivers `{timeout, Ref, Msg}`, the `start_timer` shape.
- `Bare` delivers `Msg`, the `send_after` shape.
- `ReceiveTimeout` resumes a timed BEAM receive without adding a message.
- `AwaitTimeout` resumes a timed native selective receive without adding a
  message.
- `FiberWake` asks the scheduler to poll a parked Rust fiber again.

The wheel does not interpret these values. Keeping the kind alongside the
deadline lets all timer users share ordering and cancellation without moving
process behavior into this crate.

## Ownership and scheduler routing

Each scheduler-owned `ProcessTable` owns one `TimerWheel`. Mutating operations
require `&mut TimerWheel`, so the scheduler's normal exclusive ownership keeps
the hot path lock-free. `TimerWheel` is `Send + Sync`: it can move to its owner
and immutable inspection can be shared, but DREAM does not concurrently mutate
one wheel.

Fresh timer refs use the VM domain supplied at wheel construction and the
process-wide reference counter from `dreamvm-term`, shared with other
reference-producing runtime operations and VM instances. The wheel cannot mint
an independent identity domain through `new` or `Default`; its scheduler-owned
`ProcessTable` injects the same domain used by the rest of that VM. In a
multi-scheduler VM,
`set_arming_home` stores the owning scheduler as a one-based value in the low
16-bit thread-id field of the ref's second id word, matching OTP's
`erts_set_ref_numbers`. `arming_home_of_ref` recovers the zero-based scheduler
index so a read or cancellation issued from a sibling scheduler can be routed
back to the wheel that owns the timer. A single-scheduler VM leaves the field
at zero. The third id word remains available for the counter's high 32 bits.
The current runtime configuration caps scheduler count at 1024, safely below
this 16-bit field's 65,535 usable one-based values. If that runtime bound is
ever raised past the field, startup must reject the topology or redesign the
routing stamp rather than truncate it; that future policy is not part of the
reference-packing correction.

The wheel observes the wire identity published through its VM domain. It starts
at `nonode@nohost` and follows a real distribution activation without replacing
the wheel or restamping existing timer refs. The distribution layer applies
the live node name and creation when a local ref is encoded for the wire.
VM-bound ingress classifies an exact-current round-tripped ref as Internal, and
the BIF layer validates that retained provenance before local lookup.

## Storage and complexity

The wheel combines:

- a binary min-heap ordered by `(deadline, insertion_sequence)`; and
- a hash map from timer ref to the current live registration.

Insertion is `O(log n)`, read and cancel are expected `O(1)`, and expiry is
amortized `O(log n)` per removed slot. Cancellation and replacement use lazy
heap deletion. Each live registration carries its insertion sequence, so an
old slot with a reused ref is distinguishable from the current registration.
Equal-deadline timers fire in insertion order.

Lazy deletion alone reclaims a cancelled or superseded slot only when its own
deadline reaches the heap root, so a workload that repeatedly arms and cancels
a far-future deadline would grow the heap without bound while the live set
stays small. Cancellation and replacement therefore rebuild the heap from the
live registrations once it holds at least sixty-four slots and at least twice
as many slots as live timers. Each rebuild follows at least that many
tombstone-creating operations, so the amortized cost per cancel stays `O(1)`
and heap size stays within a constant factor of the live set. Rebuilding
preserves deadline and insertion order exactly.

The insertion sequence is a `u64` correctness guard. Exhausting all sequence
values is treated as a runtime invariant violation rather than allowing a
generation collision.

Timer destinations and payloads are detached into `OffHeapTerm` when armed, so
they never become roots of the arming process. `TimerWheel::gc_root_authority`
mints the scheduler inventory's sealed zero authority only after exhaustive
owner-shape checks for the wheel, each live timer, each heap slot, and every
delivery-kind variant. Minting performs no heap or entry traversal. A new
retained field therefore fails compilation until its ownership is classified.
The scheduler keeps the authority in its typed zero-root bundle through
collection; it is not consumed during mutable root enumeration.

## Runtime integration

`dreamvm-process` owns destination validation, registered-name lookup, message
construction, delivery, and wakeup:

- Timer BIF destinations must be a local pid or an atom. The BIF layer rejects
  remote pids and other terms when the timer is armed, matching OTP.
- Registered-name atoms are resolved when the timer fires, not when it is
  armed. Re-registering a name before expiry therefore changes the recipient.
- Ordinary timer delivery uses the normal routed send path, so a destination
  may live on a sibling scheduler.
- Receive, native-await, and fiber timers compare the fired ref with the
  process's current wait state. A stale timeout cannot wake a newer wait.

The scheduler polls expiry at slot boundaries and uses `next_deadline` to bound
idle parking. Cancellation and expiry on one wheel are serialized by that
scheduler. In a cancellation race, whichever operation the owning scheduler
processes first wins: cancellation prevents delivery, while a cancellation
after expiry reports that the timer is no longer active. Cross-scheduler timer
access follows the same ordering after it is routed to the owner.

## OTP compatibility

The observable BIF contract is implemented with `dreamvm-bif-erlang` and
`dreamvm-process`. The pinned reference is
`erts/emulator/beam/erl_hl_timer.c` in OTP:

- `start_timer` produces a wrapped timeout message; `send_after` produces a
  bare message.
- zero-delay timers become due on the next expiry sweep.
- `read_timer` is non-destructive and `cancel_timer` removes the timer.
- an inactive ref produces `false` at the BIF layer.
- `cancel_timer/2` accepts `{async, Bool}` and `{info, Bool}`, while
  `read_timer/2` accepts only `{async, Bool}`; their local and cross-scheduler
  result shapes follow OTP.
- `{abs, true}` uses the same monotonic epoch as `erlang:monotonic_time`.
- relative and absolute BIF deadlines outside OTP's valid monotonic range are
  rejected before registration.

OTP uses a hierarchical timing wheel and a red-black tree for BIF timer
lookup. DREAM's heap-and-map representation is an internal choice; deadline
ordering and BIF-visible behavior remain the compatibility boundary.

## Out of scope

- Destination validation and registered-name lookup belong to
  `dreamvm-process` and `dreamvm-bif-erlang`.
- Mailbox delivery, process wakeup, and scheduler parking belong to the process
  and scheduler layers.
- Distributed ref encoding and local-ref normalization belong to the
  distribution and BIF layers.
- Host timers, async runtimes, and wall-clock scheduling do not belong in this
  sans-I/O crate.

## Verification

Unit tests cover deadline order, equal-deadline FIFO behavior, zero and
absolute deadlines, read and cancel semantics, lazy deletion, tombstone
compaction under repeated arm and cancel, caller-supplied ref replacement,
scheduler-home encoding, global ref uniqueness across concurrent wheels, and
long mixed-operation traces against a shadow model.

Process and BIF suites cover message shapes, fire-time name resolution,
off-heap payload ownership, receive-timeout wakeup, cross-scheduler routing,
timer option parsing, monotonic bounds, and ref identity across distribution.
The compatibility tests compare the public timer behavior with the pinned OTP
toolchain rather than depending on exact elapsed wall-clock values.
