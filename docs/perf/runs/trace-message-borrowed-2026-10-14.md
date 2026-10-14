# Borrowed message eligibility cache

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

Status: Candidate rejected; Trace F6 remains open

The private test-configured kernel scans membership and event eligibility once,
keeps the first borrowed row inline and caches remaining borrowed rows in a Vec.
The second eligible row admits S-1 scratch slots; complete output reserves exact
K slots before weak upgrades, destination retention or program cloning. Empty
eligibility returns without an allocation. Production remained unchanged.

The common owning message-route driver uses canonical session rows and actual
source owners, checks ordering and destinations before loops, then consumes and
retires every snapshot. Both peers use default-feature release builds. Source
was committed before measurement. Seven alternating A/A then seven alternating
A/B pairs per row run on CPU 2, or CPUs 2/3 under two fixed RwLock readers. The
frozen runner validates counter units, >=99.5% scheduling and equal digests, and
records hashes, commands, host/process snapshots and every raw sample. No Rust
compilation ran during measurement. Additional partial-eligibility measurements
were replayed after heaptrack had completed; only that final replay is retained.

S denotes registry count; K is flag/event-eligible membership count before weak
expiry and self suppression. Each leg uses max(1000, 100000/max(S,1)) snapshots
per worker. Hardware user instructions/cycles and task CPU medians follow.

| Workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| normal-s0-k0 | +0.000 | +13.213 | -3.074 | -3.252 |
| normal-s1-k0 | +2.679 | -24.355 | -18.094 | -15.766 |
| normal-s1-k1 | +0.271 | +8.500 | +7.426 | +7.008 |
| normal-s8-k0 | -1.765 | -3.794 | -4.691 | -3.550 |
| normal-s8-k1 | +1.075 | +3.080 | +5.883 | +5.348 |
| normal-s8-k8 | +0.581 | +13.831 | +28.152 | +24.000 |
| normal-s64-k0 | -0.581 | -0.513 | -4.180 | -4.046 |
| normal-s64-k1 | -1.705 | +0.413 | -2.642 | -0.581 |
| normal-s64-k64 | -0.744 | +10.180 | +23.499 | +20.741 |
| normal-s256-k0 | +0.000 | +0.917 | -4.439 | -4.146 |
| normal-s256-k1 | -0.244 | +1.152 | -4.006 | -3.398 |
| normal-s256-k256 | +0.564 | +7.314 | +22.731 | +21.983 |
| off-s256-k256 | +1.966 | +1.236 | -2.401 | -1.942 |
| absent-s256-k0 | -3.030 | +3.030 | -2.085 | -1.020 |
| expired-s256-k1 | +0.721 | +1.158 | -3.313 | -3.310 |
| self-s256-k1 | +0.718 | +1.158 | -3.293 | -3.991 |
| module-s64-k1 | -0.559 | +0.410 | -2.426 | -0.565 |
| normal-s64-k0-threaded | +0.798 | -0.577 | -3.552 | -6.313 |
| normal-s64-k1-threaded | -1.613 | +0.362 | -3.021 | -3.448 |
| normal-s64-k64-threaded | +0.467 | +7.597 | +9.752 | +10.166 |
| normal-s256-k0-threaded | -1.172 | +0.866 | -4.232 | -4.301 |
| normal-s256-k1-threaded | -0.115 | +1.106 | -3.192 | -4.338 |
| normal-s256-k256-threaded | -4.953 | +7.777 | +17.597 | +17.728 |
| normal-s8-k2 | -0.474 | +11.256 | +15.174 | +14.493 |
| normal-s64-k2 | -1.676 | +2.294 | +1.119 | +2.809 |
| normal-s64-k32 | -0.702 | +6.191 | +12.115 | +10.801 |
| normal-s256-k2 | +0.484 | +1.700 | -2.604 | -2.644 |
| normal-s256-k128 | -0.130 | +5.899 | +13.111 | +11.589 |
| normal-s64-k32-threaded | +3.418 | +9.968 | +15.589 | +15.379 |
| normal-s256-k128-threaded | +1.270 | +5.849 | +6.607 | +6.084 |

Caching reduces repeated lookup work relative to the rejected counted kernel,
but the comparison is against current production. Full 8/64/256 snapshots cost
24.000%/20.741%/21.983% more CPU, with instructions +13.831%/+10.180%/+7.314%.
Full two-reader 64/256 cost +10.166%/+17.728% CPU. S=K=1 costs +7.008% CPU.
Partial K=32 of S=64 and K=128 of S=256 also regress +10.801%/+11.589% CPU.
Several zero/single-eligibility rows improve slightly, but short runtimes and A/A
variation limit those claims. In particular the S=0 row has ~1.2ms task CPU and
increased instructions; it does not establish application throughput.

Matched heaptrack runs perform 100 snapshots plus one pre-loop correctness
snapshot. Fourteen pairs confirm 101 fewer allocations when S>0 and K=0 (also
off events), unchanged allocations for K=1, and 101 **more** allocations when
K>1. Returned Vec capacity is 96*K bytes for eligible live rows: S=256,K=1
falls 24576->96; K=2 falls 24576->192; K=128 falls 24576->12288; K=S stays
24576. Expired K=1 retains 96 output bytes despite emitting zero routes.

Returned capacity does not describe the transient memory trade. The cached
borrowed tuple contains u64, u32 and two references (32 bytes on this target).
Once K>1, source requests 32*(S-1) scratch bytes alongside the 96*K output:
8160 bytes at S=256 even for K=2. Dense selection thus adds that scratch to an
unchanged 24576-byte output. These are source-requested backing sizes, not a
measured transitive owner census or process RSS claim. Heaptrack independently
proves the additional allocation; its profile timings and peaks include profiler
overhead and are not compared as codec performance.

Fresh-eyes review found no correctness blocker. Source borrowing, complete
capacity admission before destination retention, weak/self suppression, original
program cloning and default-first/newest-custom-first ordering remain intact.
Trace unit, flag integration and doc tests pass; owning all-target clippy and
formatter pass. The kernel is private cfg(test), had no runtime consumer and
is absent from accepted source. Refusal, exact program identity and Port tests
would be required before adoption of a future kernel; these performance results
already reject this one, so no runtime semantic qualification is claimed.

Source tags are `perf/trace-message-routes/baseline` and
`perf-rejected/dreamvm-trace/borrowed-message-eligibility`; historical experiment label
`experiment/trace-message-borrowed` identifies the archived candidate. The
[raw packet](trace-message-borrowed-2026-10-14.json) includes all thirty comparison
rows, fourteen allocation pairs, compile/test/lint output and exact commands.
The finding remains genuine and open. The next design must address the dense
extra allocation/control cost as well as sparse retained capacity. No backlog
entry or production selector was introduced. Documentation effect is private
experiment evidence only.
