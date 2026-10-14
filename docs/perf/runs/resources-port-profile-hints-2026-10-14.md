# Port profile pending-edge hints

The ordinary scheduler profile drain queries `PortProfileJournal::front`
even without captured port activity. Two private candidates added an
AtomicBool empty hint beside the existing mutex. The queue remained the sole
authority; reserved credits never published the hint. Capture stored true before
notification; pop and close stored false after removing the last event, before
cancellation callbacks. The second candidate avoided stores while a nonempty
queue remained nonempty. Both candidates are rejected and deleted; the original
journal source is restored. No backlog work or production selector remains.

## Matched measurements

Default-feature ordinary release builds on the same integration base and host
compare the original owning methods against each candidate. Each row has seven
alternating A/A pairs, then seven alternating A/B pairs. Instructions/cycles are
user hardware counters; CPU is actual child wait4 user+system time. Initialization/retirement are included. Hardware counters and raw perf
task-clock include the common Python wrapper; wait4 CPU accounts for the
actual child only. No Rust
compilation overlaps timing. The raw packet retains scheduled task-clock,
commands, inputs, digests, source trees, executable hashes and host snapshots.

Each one/four-table row has one sole drain per journal, matching scheduler port
table ownership. Empty performs fixed front checks; populated repeatedly peeks
a captured active edge while retaining its worker token; traffic reserves,
activates, completes and drains both edges per operation. Worker rows have one
additional pinned producer per table, with the owner draining concurrently and
retrying capacity refusal without changing ownership. These rows check exact
sequence, port identity, active/inactive alternation and complete credit
retirement. They isolate owning operations, not scheduler or application
throughput. One/four drains use cores 2 or 2..5; one worker pair uses 2/3 and four
worker pairs use 0..7, all in the same cpu_core PMU. An initial hybrid-PMU worker
attempt was rejected by the runner before qualification; no partial counter
sample is used.

| Hint stores | Work | Tables | Instructions % | Cycles % | CPU % | A/A CPU % |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| every event | empty | 1 | -17.151 | -84.036 | -90.699 | +0.143 |
| every event | empty | 4 | -17.163 | -84.164 | -90.143 | -0.013 |
| every event | populated | 1 | +9.537 | +1.708 | +1.326 | -0.555 |
| every event | populated | 4 | +9.537 | +1.480 | +2.017 | +0.406 |
| every event | traffic | 1 | +0.664 | -3.077 | -3.291 | +0.334 |
| every event | traffic | 4 | +0.670 | -3.197 | -3.709 | +0.108 |
| every event | worker | 1 | -0.200 | +17.195 | +2.635 | -4.872 |
| every event | worker | 4 | +4.624 | +22.484 | +15.563 | -2.237 |
| queue boundary | empty | 1 | -22.875 | -84.358 | -90.856 | +0.169 |
| queue boundary | empty | 4 | -22.880 | -84.407 | -90.300 | +0.176 |
| queue boundary | populated | 1 | +5.729 | +3.143 | +3.300 | +0.006 |
| queue boundary | populated | 4 | +5.718 | +2.851 | +3.378 | +0.087 |
| queue boundary | traffic | 1 | +4.098 | -2.084 | -2.222 | +1.062 |
| queue boundary | traffic | 4 | +4.099 | -2.191 | -2.259 | -0.101 |
| queue boundary | worker | 1 | +6.699 | +37.184 | +17.553 | -2.200 |
| queue boundary | worker | 4 | +6.876 | +28.527 | +14.298 | -3.611 |

Both hints substantially reduce isolated empty-check CPU. They also add cost to
populated peeks and, decisively, concurrent worker publication: four pairs use
15.563%/14.298% more CPU and 22.484%/28.527% more cycles. Corresponding A/A CPU
is-2.237%/-3.611%. The unconditional-store single-pair CPU result is noisy
(+2.635%, A/A-4.872%); it is not independently decisive. The queue-boundary
single-pair result also regresses (+17.553%, A/A-2.200%). Avoiding a cheap empty
mutex does not justify this added active-publication cost and derived state.
There is no claimed application speedup and no production allocation/layout
change. Neither a fixed percentage threshold nor a deferred feature decides the
rejection.

## Correctness and review

All 285 restored owning tests/doctests, formatter and owning all-target
clippy pass. Five private release owning journal tests pass, including the original FIFO test and
private controls for reserved-but-empty/disabled capture, guaranteed full-queue
refusal, cancellation callback unwind and 2000 enabled owner waiters receiving
concurrent worker publication. Already captured events remain drainable after
capture is disabled. Poisoned-lock recovery retains the remaining queue after
cancellation unwind. Fresh-eyes review found no coherence/progress blocker;
rejection is for measured costs. The private probes, test-only fields and
harness are deleted after rejection, with exact source retained in branch
history. No branches or tags were added. Documentation effect: maintainer-only
performance evidence; public behavior and API remain unchanged.

Replay the preserved owning `port_profile::perf::fixed_work` source with
`scripts/perf-fixed-compare.py --task-cpu wait4-total` and the packet's exact
source/environment/arguments. The [raw packet](resources-port-profile-hints-2026-10-14.json)
contains all 16 rows. The self-contained [rejected ledger](../rejected/dreamvm-resources.md)
records the decision. Resources F10 is processed as a measured rejection.
