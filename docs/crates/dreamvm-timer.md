# dreamvm-timer

Layer: 5

## Purpose

`dreamvm-timer` owns the deadline-ordered one-shot timer store and the
VM-owned paired clock. It does not deliver messages or wake processes.
The same clock epoch serves timer BIFs and scheduler expiry, so an absolute
deadline computed by `erlang:monotonic_time(millisecond)` is comparable to
the scheduler's poll time.

## Selected ownership

Owner-transfer preadmission may mint an immutable weak retirement receipt
for the exact original wheel. Its optional owner token is created only at that
boundary and drops after the wheel's entries, heap and retained backing.
Receiver closure alone is not retirement. The receipt grants no timer access,
cancellation, delivery or lifecycle mutation; ordinary timer use allocates no
receipt token.

`TimerWheel` is a scheduler-owned, sans-I/O data structure. A timer payload
is an immutable `OwnedTerm` outside every process heap. The wheel retains a
scalar local pid or atom destination. It never retains an execution word,
process root, raw `Term`, or arena-backed copy. A fired message is returned
as one move-only `FiredTimer`; the scheduler installs its optional payload
under the destination's complete root inventory.

A message timer is installed in two steps. `reserve_selected_ref` mints its
identity; `reserve_selected_insertion` reserves the map and heap capacity.
After the caller builds the payload, `commit_selected` consumes all parts
without allocation. A rejected commit returns the intact ref, destination,
and payload. Resident receive, await, and fiber deadlines carry no message
owner and use the corresponding selected deadline entry points.

`read` and `cancel` return remaining milliseconds for a live ref. Expiry
returns at most the next due `FiredTimer`, allowing the scheduler to settle
one destination transaction before taking its successor. A stale heap slot
from cancellation or replacement cannot fire. Equal deadlines preserve
insertion order. Relative deadline computation saturates at `u64::MAX`; the
BIF layer rejects values outside OTP's narrower monotonic-time range.

A checked receive cancellation validates the exact reference, recipient and
payload-free ReceiveTimeout kind through one occupied-entry lookup. Other
kinds, recipients and absent entries remain unchanged. Successful removal uses
the same lazy slot deletion and optional compaction as ordinary cancellation.
The scheduler uses it only after qualifying its original receive candidate.

The wheel exposes an exact-entry pause move for recipient suspension. Only a
live timer addressed directly to the qualified PID can leave the wheel;
name-addressed, cancelled and already fired timers cannot enter that cohort.
The move-only paused value retains the original reference, remaining duration,
delivery kind and sole detached payload. Complete rearm capacity admits before
publication. Rearming mints a fresh internal reference on the selected wheel,
preserving the payload verbatim, including an old public timeout reference
inside a wrapped message. Refusal retains the exact paused value. These wheel
primitives do not themselves activate suspension or change process ownership.

A recipient timer may carry one weak, purpose-specific active-membership
retirement capability. Cancellation and committed expiry invoke it only after
removing the exact wheel entry. It removes active membership in the original
recipient cohort, never a paused payload.
Selected insertion accepts the preadmitted weak capability in that original
map insertion. Bounded cancellation checks the remaining duration through the
same occupied entry before removal; an oversized result preserves the timer
and recipient membership for allocating result preparation.
Taking an entry for suspension does
not invoke retirement. The wheel owns no strong process or cohort reference.
Paused entries retain their original insertion sequence so the suspend owner
can order a complete equal-deadline rearm before publication.

## Delivery and routing

`DeliveryKind` records the action at expiry:

- `Wrapped` delivers `{timeout, Ref, Msg}` for `start_timer`.
- `Bare` delivers `Msg` for `send_after`.
- `ReceiveTimeout` resumes a timed BEAM receive without a message.
- `AwaitTimeout` resumes a native selective receive without a message.
- `FiberWake` schedules a parked Rust fiber without a message.

An atom destination is resolved when the timer fires, matching OTP. A pid
must be local when armed. The process and BIF layers validate those rules and
route a fired result through the ordinary send path. Each scheduler owns one
wheel. A one-based scheduler-home stamp in a timer ref's second id word
routes sibling-scheduler reads and cancellation to that owner. The VM domain
supplied at construction mints refs from the shared reference counter.

## Storage and limits

The wheel combines a binary min-heap ordered by deadline and insertion
sequence with a ref-keyed hashbrown map of live entries using the standard
RandomState hasher. Insert is `O(log n)`; read and cancel are expected `O(1)`;
expiry is amortized `O(log n)` per removed slot. A borrowed occupied-entry
lookup validates sequence and removes the live timer through the same probe.
Vacant and stale probes allocate no key or storage and preserve membership;
delivery moves the original heap-slot ref into the fired timer.
Cancellation and replacement use lazy heap deletion. When total heap slots
reach at least sixty-four and at least twice the live-entry count, the wheel
rebuilds from the live map to bound retained tombstones while preserving order.
If the live map's historical capacity exceeds current heap length, compaction
first admits a dense replacement map with the same hasher state. Both map and
heap capacity admit fallibly before any live entry moves. Original ref keys and
payloads move intact; the old map retires empty. This bounds later scans after
large expired batches. Ref identities clone without allocation, so refusal of
either optional scratch leaves the original entries and slots for a later pass
and cannot turn an already committed cancellation into a failed or panicking
BIF terminal.

The insertion sequence is a nonwrapping `u64` correctness guard. Exhaustion
is an invariant failure because reusing a sequence could make an old slot
indistinguishable from its replacement.

## Verification

Selected unit tests cover detached payload ownership, exact refs, deadline
order, cancellation, and payload-free resident deadlines. Process and BIF
real-BEAM differential tests cover wrapped and bare delivery, fire-time name
resolution, cross-scheduler routing, timeout wakeup, monotonic bounds, and
reference identity against the `mise.toml`-pinned OTP. OTP's reference for
timer behavior is `erts/emulator/beam/erl_hl_timer.c`.

## VM clock

`VmClock` owns a paired clock, correction anchor, immutable warp mode and
single-mode finalization state. Ordinary observation extrapolates the committed
anchor and published offset. A due correction or finalization produces one
scalar `ClockUpdate`; the scheduler must preadmit the original time-offset
monitor cohort before committing it. Exact clock identity and a nonwrapping
generation reject stale proposals while returning the original proposal.
No observation discards an offset-change notification.

The safe Unix host adapter qualifies `CLOCK_MONOTONIC` and
`CLOCK_REALTIME` through rustix, including their reported resolutions. Linux
MONOTONIC is nondecreasing and subject to NTP frequency adjustments, unlike
MONOTONIC_RAW ([Linux clock_gettime manual](https://man7.org/linux/man-pages/man2/clock_gettime.2.html)). The corrected-OS-clock branch uses
pinned OTP `erl_time_sup.c` error correction: signed coefficients over 2048,
resolution-derived thresholds, short correction checks and microsecond offset
publication. Preliminary single mode retains an unpublished shadow offset;
finalization publishes one admitted change and returns its prior state.

`VirtualClock::for_vm_clock` binds the existing virtual override to this same
owner. Frozen observations pair the virtual monotonic value with the owner's
published offset without sampling native clocks; checked addition preserves
representability refusal. Offset-only readers borrow that same committed
value without cloning the VM owner. Its first freeze seeds the owner's
committed monotonic observation;
the original override and test capability retain their existing identity.

VM construction qualifies the clock before publishing runtime state. Registry
and scheduler siblings retain that exact owner, and production BIF readers use
its paired observations. Monitor producer and terminal integration must preserve
the same notification admission boundary. Other Unix hosts retain OTP's
bounded drift measurement window in the same
clock owner and generation-qualified update. The window uses reported host
resolution, excludes wall-clock steps, and limits frequency corrections using
pinned `erl_time_sup.c` rules. Its publication remains part of the original
prepared update, so rejected proposals cannot advance drift history.
Linux compiles out the unused drift window from clock state, proposals and
commit guards. Standalone drift-estimator tests remain enabled on Linux;
non-Linux hosts retain their window and publication rules.

Windows uses the isolated necessary-FFI `windows_clock` adapter under ADR
0021. The crate denies unsafe code elsewhere. Standard clock APIs do not
expose QPC frequency, rustix has no Windows clock adapter, and the existing
safe dependency provides no timer wrapper. Checked Windows ABI calls supply
QPC/QPF and OTP's GetSystemTime/SystemTimeToFileTime pairing. Counter samples
discard the same ten low bits as pinned `sys/win32/sys_time.c`; wall-clock
resolution follows that source's 100 Hz qualification, independently of
FILETIME representation. Windows remains an uncorrected host and uses the
same VM-owned drift estimator. Native Windows compilation and replay are
required for official release qualification; Linux iteration does not gate on
those checks and cannot establish native Windows behavior.

Ordinary observations, deadline reads and admission sample only native
monotonic time. Correction polls sample wall time only after the committed
correction deadline is due. Construction and finalization retain monotonic-then-
wall sampling. Readers share a read lock; admission retains the exclusive write
guard until commit or cancellation. Only a panic under the write guard poisons
the clock.

Native source-info queries sample only their requested native provider,
without VM correction or virtual overrides. Per-source resolution reports
ticks per second from that source, not the combined correction error bound.
Windows reports QPC frequency and its discarded-bit effective frequency,
and GetSystemTime at its native 100 Hz qualification.
