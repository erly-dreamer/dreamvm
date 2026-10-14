# Empty lifecycle wake epilogues

Every scheduler slot restores its owner guards, flushes lifecycle wake debt,
then releases its retained coordinator Arc. An empty flush now uses an Acquire
load and returns without exchanging false for false. A true probe retains the
same AcqRel exchange and Notify call. The probe clears no debt and creates no
phase, admission or wake authority; every producer still owes its out-of-guard
flush before parking.

## Fixed work

Default-feature release peers exercise the actual TraceLifecycleControl on
CPU2 or fixed sibling CPUs2/3/4/5. Each row has seven alternating A/A then seven
alternating A/B pairs. Counters are user instructions/cycles; CPU is actual
child wait4 user+system, with scheduled perf task-clock also retained. No Rust
compilation runs during timing. Initialization and complete retirement and the
same wait4 wrapper are included in both legs.

The private nine-row matrix covers bare empty flush, the empty slot's real
Arc-clone/flush/drop sequence, forced debt, actual admitted publication/drop,
and actual reservation/drop. One/four threads share the coordinator; reservation
is single-owner. Shared active rows allow notification coalescing: their digest
counts fixed flush work, not a prescribed number of delivered notifications.
The barrier test separately enables2000 real Notified waiters and races actual
publication retirement/producer flush against a slot flush; every waiter is
ready after restoration. Existing exact-generation, stale/foreign owner and
immediate takeover tests remain intact.

Private empty-slot CPU falls21.976% with one thread and53.486% with four;
A/A is+0.182%/-0.852%. Bare-empty CPU falls87.282%/97.693%, but that excludes
the slot's mandatory Arc ownership traffic and is not a slot/application gain.
Forced four-thread debt CPU increases5.401% (A/A+2.897%); one-thread debt is
-0.103%. Actual publication CPU is-0.079%/-16.531%, reservation-0.234%.
The extra true-path load/branch is an explicit trade, not a claim that every
flush is cheaper. These are owning epilogue results, not whole-scheduler or
application throughput.

## Final production comparison

The selected ordinary production method removes the private test gate. Its
source tree is identical before and after the baseline-consumer diagnosis;
exact revisions/trees are retained in the packet. The independent final pass
rebuilds the production peer and repeats slot and shared active controls:

| Work | Threads | Instructions % | Cycles % | CPU % | A/A CPU % |
| --- | ---: | ---: | ---: | ---: | ---: |
| slot | 1 | -2.190 | -19.459 | -22.159 | -0.266 |
| slot | 4 | -1.429 | -46.960 | -48.050 | -2.312 |
| debt | 4 | +2.417 | +1.756 | +3.970 | -1.255 |
| publication | 4 | -0.817 | -2.969 | -13.460 | +0.588 |

The repeated forced-debt cost is accepted for the common empty-slot reduction.
No state layout, allocation, notification authority or callback-under-lock
boundary changes. All285 owning tests/doctests, formatter and owning all-target
clippy pass. Fresh-eyes source and harness review found no lost-wake blocker.

All seven real scheduler tracing consumers pass: three cross-scheduler cases
and four trace-session smoke cases. The first parallel run exposed a brittle
literal0/1 weak-handle assertion, also reproduced in seven original-method runs;
the same case alone passed on both implementations. OTP's
`erl_bif_trace.c::erts_trace_session_init` uses a monotonic next_weak_id, and
`trace.erl` explicitly declares weak handles opaque. A pinned-OTP probe with
one unrelated intervening session produces sess_a0 and sess_b2. The test now
checks exact identity across queries, names, nonnegative distinct monotonic
IDs, legacy/default shape and untraced absence. Runtime session allocation and
indexing are unchanged. Original failing diagnostics remain in the packet;
normalizing opaque identities does not skip or mask a semantic assertion.

The [raw packet](resources-lifecycle-wake-2026-10-14.json) retains all13 matched
rows, exact source/binary identities, inputs, commands, counter samples, digest,
environments and hashes/paths for build, owning-check and consumer diagnostics.
Replay `trace_lifecycle::perf::fixed_work` with the recorded environment and
`scripts/perf-fixed-compare.py --task-cpu wait4-total`. No experiment branches
or tags were created. Documentation effect: maintainer performance evidence;
public lifecycle and BEAM tracing semantics are unchanged. Resources F3 is resolved.
