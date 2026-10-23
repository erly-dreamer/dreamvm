# Modern socket exit association candidate

This is an inactive, private `dreamvm-bif-inet/socket-exit-associations`
candidate. No runtime selection or performance result is established. Its
documentation effect is maintainer-only; the public socket contract is unchanged.

The unresolved decision is whether derived PID-to-socket lookup pays for its
admission, liveness, allocation, and synchronization costs by avoiding unrelated
socket scans on process exit. Keep or reject that one decision after normal
release A/A and seven interleaved A/B repetitions. Delete the private selector
and losing implementation after selection. Git retains the source; record
useful findings concisely and keep raw captures outside the repository.

## Original authority and lookup lifetime

`PrimSocketRegistry` retains the only live descriptor map. The lookup stores
the original PID and all three reference words, without retaining descriptors.
It checks the PID's original VM identity domain before hashing or lookup. A
controller contributes one ticket; each real `SelectRegistration` contributes
one ticket. Multiple operation classes and controller membership share a count
for a PID/socket pair. A final ticket removes the socket row and then its empty
PID row. Top-level map capacity can retain its high-water allocation.

A registration ticket lives until the original registration's final Arc drop.
Cancelled readiness tasks, sendfile owners, and retained resume receipts can
therefore retain conservative stale lookup rows. Cleanup may visit those rows
again, but cannot omit an original live registration. No ticket retains a
socket, changes a queue, or retires a descriptor. The benchmark must report
stale rows and table capacity, rather than calling every retained row live work.

Controller tickets are prepared before accepting an open/adopt/accept result.
Rejected construction drops the same unpublished descriptor and ticket. Transfer
reserves its target ticket before its accepted result, then replaces the original
owner and its ticket under the existing slots/state/owner locks. Explicit close,
controller exit, and transfer to a dead target withdraw the controller ticket
under the original live-slot lock before removing the live slot. Registration
tickets remain independent through that transfer.

## Exit and admission ordering

Exit first snapshots associated keys, releases the association lock, resolves
them through the original live map, and runs the original six operation
retirement helpers. Queue mutation, FIFO promotion, native-ingress cancellation,
sendfile retirement, and current-versus-follower controller-exit notification
rules remain in those existing helpers.

Controller selection uses a second, fresh association lookup while holding the
original live-slot lock. It rechecks every actual owner before removal. Reusing
the earlier requestor snapshot would miss a transfer that had observed its target
alive before Closing publication, so that shortcut is prohibited.

A first late operation needs more than a derived snapshot. Ticket reservation
checks the original VM `LiveSet::contains` callback while holding the association
lock. If it sees live, the ticket is visible before the exit observer can
snapshot the lookup; if Closing has already been published, no registration is
admitted. Queue admission reserves this ticket under the existing queue and
pending locks before replacing any previous request. Connect reserves it before
its host connect attempt. This preserves the original per-slot retirement
boundary without adding an exiting-PID tombstone authority.

The scheduler binds that same framework callback before any BEAM dispatch.
`LiveSet` releases its shard and arrival-state locks before invoking its close
observer, and has a test for that fact. The callback is the framework's original
liveness observation, not a user callback. It must not reenter socket registry,
queue, owner, or association operations. A standalone/test registry without the
bound liveness callback retains both original complete scans. Snapshot allocation
refusal also selects the original complete scan; it never skips cleanup.

Association mutation never takes a registry, queue, owner, state, or registration
lock. Ticket Drop only locks its association table and removes scalar rows.
Admission can take queue/pending then association; transfer and controller
selection can take slots/owner then association. No reverse association-to-owner
edge is introduced. Controller liveness retains its original slots-lock handshake
and result ordering; it does not use the new requestor-refusal check.

## Qualification still required

Source-only constructed tests force the actual queue/association admission and
slots/state/owner transfer boundaries with channel-gated liveness observations.
The transfer case deliberately captures an empty requestor cohort before the new
controller is published, then requires the second controller lookup to close it.
The admission case observes live under the real locks, publishes simulated
Closing, and requires either retirement of that admitted request or refusal of
a later first request. These are boundary tests, not a replacement for real
`LiveSet` lifecycle and scheduler/CLI coverage: publication and close methods on
`LiveSet` are private to its owning process crate. No API is widened for tests.

Per-table test-only refusal hooks reject reservation before map/queue mutation,
and snapshot refusal exercises the original complete fallback on an actual
unindexed pending reader and controller close. The reservation control retains
the exact previous writer Arc and checks a real nonblocking listener sees no
connection from the refused connect. All channels have bounded waits. Test hooks
are absent from ordinary release libraries and do not introduce runtime policy.

The source is unformatted and uncompiled until the orchestrator grants a focused
execution lease. Existing real socket cancellation, controller, close, sendfile,
and VM-isolation coverage must remain green, followed by owning normal-library
release controls. No whole-suite run belongs to this worker.

Measure unrelated exit churn at zero, one, 64, and 4096 sockets; controller and
noncontroller exits; populated FIFO head and follower cleanup; active sendfile;
retry/replacement, cancellation, explicit close, and live/dead ownership transfer.
Include repeated operations on one busy socket, many low-churn sockets, concurrent
requestors, retained cancelled registration Arcs, and unavailable-liveness fallback.
Price operation admission and first-use allocation as well as exit work. Record
CPU, cycles, instructions, lock/visit counts, operation digests, index rows and
capacity, ELF size, and RSS. Real application throughput is a separate claim.
