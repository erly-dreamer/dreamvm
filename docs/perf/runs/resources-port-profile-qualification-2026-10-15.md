# Empty port profile journal checks

The scheduler queries each table's port profile journal at ordinary slot
boundaries even when profiling is disabled. The selected implementation uses
one derived AtomicBool to skip the mutex when no actual edge is queued. The
original mutex remains authoritative. All hint stores occur under it: capture
pushes then stores true before notify_one; pop and close store whether edges
remain before invoking cancellation callbacks. Reserved credits never set the
hint, and disabling profiling does not hide previously captured edges.

A false observation may race capture. The scheduler checks during slot work
and may create its notification future later, when parking. notify_one retains
a permit for that later wait or wakes an existing waiter; the existing polling
fallbacks remain. The global delivery gate also requires sequence == next, so
an earlier concurrently captured port edge cannot be overtaken by later local
profile work. No membership, delivery order, capacity or cancellation authority
moves to the hint.

## Qualification

Default-feature release owning-crate peers run seven pinned alternating A/A
pairs followed by seven alternating A/B pairs per row. One/four independent
journals each have one drain; threaded traffic adds one real producer per
journal. Single-owner cores are 2 or 2..5; producer/owner pairs use 2/3 or 0..7
on the same cpu_core PMU. No Rust builds overlap timing. Instructions and cycles
are user hardware counters, while CPU is actual child wait4 user+system time.
Raw perf task-clock and hardware counts include the common wrapper; child CPU
excludes wrapper CPU. Source/tree, executables, environment, commands, work
digests and all samples are retained in the sidecar. These are journal costs,
not VM throughput, tail latency, or application speedups.

The harness exercises actual reserve/activate/drop/front/pop with canonical
Port identities, exact sequence and active/inactive ordering, and zero final
reserved credits/active workers. Empty uses 10 million total probes, populated
3 million retained-edge peeks, synchronous traffic 500 thousand complete
operations. Short threaded traffic uses 250 thousand operations; extended and
final threaded rows use one million. Work divides evenly across four journals.
The timestamp callback assigns sequence within each journal; this does not
measure shared VM-wide timestamp contention.

Threaded owners enable Notified before checking and await on empty; producers
use actual reserve_reader capacity waits. This harness protocol is stronger
than the scheduler's later-wait protocol. A separate test publishes after an
empty check but before creating the owner waiter and proves stored-permit
progress. Other controls cover already enabled concurrent waiters, disabled
capture, reserved-but-empty journals, bounded refusal, cancellation callback
unwind, and owner unwind releasing a genuinely capacity-waiting reader. Await
attempts are recorded; they are not counts of OS parks or context switches.

## Final production comparison

| Work | Tables | Instructions % | Cycles % | CPU % | A/A CPU % |
| --- | ---: | ---: | ---: | ---: | ---: |
| parked | 1 | +31.990 | +7.548 | -0.025 | +4.927 |
| parked | 4 | +15.048 | -9.913 | -6.252 | +8.298 |
| empty | 1 | -31.952 | -84.344 | -90.863 | +0.043 |
| empty | 4 | -31.949 | -84.372 | -90.446 | +0.115 |
| populated | 1 | +1.850 | +0.025 | -0.029 | +0.187 |
| populated | 4 | +1.848 | +0.044 | -0.149 | +0.259 |
| traffic | 1 | -0.410 | -3.409 | -3.295 | -0.010 |
| traffic | 4 | -0.403 | -3.371 | -3.718 | +0.011 |

Empty gains repeat the private pass's -90.594%/-90.269% CPU; populated private
CPU is +0.067%/+0.110%, synchronous traffic -3.984%/-3.973%. Concurrent active
profiling is coupled and noisy: private short rows are +11.701%/+5.796% CPU;
extended rows -0.129%/+4.794% (A/A +6.597%/-0.720%). Four-table extended A/B
CPU ranges overlap: A 1545..1771 ms, B 1369..1810 ms. Final A/A is itself
+4.927%/+8.298%. Final negative CPU deltas therefore do not establish a
concurrent throughput gain or erase earlier observed costs. Instructions rise
in each pass, alongside changed await attempts; this cannot isolate producer
store cost. User cycles omit kernel work, whereas total CPU includes it.

Accept the simple hint for the robust unconditional empty-check reduction,
near-parity populated checks and improved synchronous traffic, explicitly
accepting the uncertain optional-active-profile cost. Shallow journal storage
rises 144 to 152 bytes on this host; JournalState remains 48 bytes. This is
payload layout, excluding Arc headers, allocator bins and transitive storage;
no RSS gain is claimed. No extra allocation or mutable authority is added.

The boundary-only store alternative adds queue-length conditionals. Its
extended CPU is -2.107%/+3.754%, A/A -0.038%/-3.061%, instructions
+31.473%/+47.195%, cycles +6.612%/+22.479%. It establishes no advantage over
the simpler selected implementation and is deleted from the current source.
The owning rejection ledger retains its source shape and reopen condition.

The older [busy-poll record](resources-port-profile-hints-2026-10-14.md) remains
immutable. Its rows are valid stress evidence, but a faster empty probe changes
retry frequency. Its original publication-cost attribution was too broad and
cannot justify rejecting scheduler use. This qualification supersedes that
provisional verdict without rewriting its raw data.

Owning formatter, full resources tests/doctests and all-target clippy pass;
seven final release journal tests pass. The real cross-scheduler profile test
and all six statistics/profile fixture tests pass with test-observability.
Fresh-eyes review checked mutation ordering, notifications, cancellation unwind
and the global sequence gate, and corrected the initial description of owner
waiter arming. No production scheduler source or oracle changes are needed.

The [index](resources-port-profile-qualification-2026-10-15.json) and compressed
raw sidecar retain all 20 new matched rows and exact source identities.
Replay the owning test port_profile::perf::fixed_work with each recorded
environment and scripts/perf-fixed-compare.py --task-cpu wait4-total. No new
branch or tag is created. Documentation effect: maintainer contract/evidence;
public API and BEAM-visible profile semantics are unchanged. Resources F10 is
resolved.
