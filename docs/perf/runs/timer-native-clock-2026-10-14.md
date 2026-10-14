# Native VM clock reads

Ordinary observations, scheduler deadline queries, correction polls and native
source-info calls no longer sample an unused wall clock. Due correction and
finalization retain the original monotonic-then-wall pair. Sibling readers share
one RwLock; admission validates and holds its exclusive write guard through
publication or cancellation. There is no runtime selector or second clock owner.

The source remains safe Rust. Windows extracts the existing audited QPC and
FILETIME samplers, preserving the discarded-bit mask and checked conversions.
Native Windows compilation and replay belong to official release qualification
under the maintainer's instruction; these Unix measurements do not qualify it.

## Workload and decision

Default-feature release executables exercise the owning VmClock directly.
Each row has seven alternating A/A pairs followed by seven alternating A/B
pairs. One reader is pinned to CPU2; four sibling readers use distinct CPUs
2/3/4/5. Writer stress adds CPU3 or CPU6. The hardware counters are
instructions:u and cycles:u. CPU is the actual child's wait4 user-plus-system
CPU; raw scheduled perf task-clock is also retained. Hardware counters include
the common Python wait4 wrapper and initialization. No Rust compilation runs
concurrently with timing.

The private rebased comparison contains 46 rows: observation, deadline wait,
not-due poll and their mixed workload for all four policies with one/four
readers; due correction for each policy; both source-info providers; and
concurrent finalization stress for each policy and reader count. Single-reader
CPU falls 17.600–28.403%, with instructions down19.976–31.729% and user cycles
down14.443–23.076%. Shared-reader CPU falls31.194–58.916%, instructions
24.614–36.725%; user cycles range from -47.771% to +23.601%. A/A shared CPU
is noisier, reaching -24.582%/+25.596%; individual shared rows are not precise
application throughput estimates. Every mixed shared row improves against the
current mutex owner. The final production comparison independently rebuilds
and repeats mixed, due, source-info and writer controls from the selected source.

Concurrent writers perform500 original prepare-finalize/admit/commit
transactions while each reader performs200000 observe/wait/poll iterations.
This is repeated finalization stress, not correction cadence or scheduler
notification throughput. Every measured update completes while every reader
still has unfinished work; this does not prove continuous lock contention.
Writer CPU improves20.195–42.973%. Four-reader per-leg p95 latency medians rise
from7.836–8.062us to10.371–12.025us. One-reader p50 also rises in the matched
runs; the largest candidate transaction across measured A/B legs is37.975us.
No bounded OS fairness guarantee is inferred. The higher writer tail is accepted
for lower repeated read cost; publication remains exclusive and the continuous
reader progress test completes100 due publications per policy within its budget.

## Attribution and semantics

Earlier mutex-only split sampling saved single-reader CPU but produced conflicting
shared-reader results. A matched user-cycle profile attributed about69.45% of
baseline and67.63% of that candidate's samples to Mutex lock contention.
These profiles explain the read-lock candidate; they are not timing evidence.
A separate three-way comparison isolates paired Mutex, paired RwLock and split
RwLock. Split sampling alone can cost more than paired sampling with a RwLock
under contention; acceptance compares the complete candidate with current
production, rather than claiming each intermediate choice is universally faster.

Provider seams prove not-due polling invokes only monotonic sampling even when
wall sampling would fail, while due and finalization require the ordered pair.
Tests preserve original proposal identity, stale-generation rejection before
sampling, generation exhaustion, cancellation, no-warp correction, preliminary
single shadow state, finalization's prior state and offset-change custody.
Readers observe monotonic values with checked system=monotonic+offset pairs.
Only panics under the write guard poison the clock; readers cannot mutate it.

Documentation effect: maintainer sampling/locking contract; public time values,
BEAM publication semantics and virtual-clock identity remain unchanged.


## Final production qualification

The independently rebuilt22-row production comparison uses the same frozen
paired-mutex baseline. All warp modes retain one/four-reader mixed, due and
concurrent writer controls, with both source-info providers also retained.

| Policy | Readers | Mixed instructions % | Mixed cycles % | Mixed CPU % | A/A CPU % |
| --- | ---: | ---: | ---: | ---: | ---: |
| no | 1 | -27.159 | -21.501 | -23.892 | -0.172 |
| no | 4 | -30.722 | +19.446 | -35.491 | -3.712 |
| single | 1 | -27.164 | -21.827 | -23.779 | -0.424 |
| single | 4 | -30.994 | +16.312 | -41.470 | -8.209 |
| single-final | 1 | -27.156 | -22.180 | -24.106 | +0.488 |
| single-final | 4 | -31.007 | +9.082 | -44.321 | -3.127 |
| multi | 1 | -27.164 | -21.864 | -23.792 | -0.221 |
| multi | 4 | -30.842 | +12.359 | -42.088 | -1.738 |

Four-reader writer p95 per-leg medians rise7.469–7.725us to11.476–11.959us.
The largest final candidate A/B transaction is44.124us. All500 transactions
in every final measured leg finish with all readers' work still active. Final
due-control CPU falls6.643–6.859%; both source-info controls improve about9%.
These are owning-clock results, not an application or whole-VM speedup.

All29 timer unit tests, one doctest, formatter and owning all-target clippy
pass. The real BEAM clock-monitor fixture agrees with the pinned OTP and
preserves both tagged notifications through single finalization. Fresh-eyes
reviews cover source, exclusive admission, writer-overlap qualification and
Windows extraction. No whole-suite sweep was run.

The [raw packet](timer-native-clock-2026-10-14.json) contains all68 matched rows,
source revisions, compiler outputs in retained build paths, executable hashes,
commands, environments, counter samples, writer distributions and hashes/paths
for preceding source-attribution evidence. Source lives on the primary audit
branch; no experiment branch or tag is needed. Replay the owning drivers with
`scripts/perf-fixed-compare.py --task-cpu wait4-total`, the recorded environment,
and `--ignored --exact clock::perf::native_fixed_work --nocapture` or
`clock::writer_perf::native_writer_fixed_work`. F1 is resolved.
