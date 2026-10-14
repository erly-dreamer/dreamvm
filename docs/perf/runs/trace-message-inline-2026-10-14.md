# Inline borrowed message eligibility

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

Status: Candidate rejected

The private cfg(test) kernel caches eight borrowed eligible entries inline;
overflow admits a Vec of S-8 entries at the ninth eligible membership. Each
entry borrows the session ID, canonical flags/association/order tuple and
message-event source. Output admits exact K seats before any destination
retention or program cloning. Suppression and original session sorting follow.
Production did not consume this kernel and is unchanged after rejection.

Both peers use the same default-feature release owning message-route driver.
Source was committed before measurement. Thirty-four rows each have seven
alternating A/A followed by seven alternating A/B pairs, pinned to CPU 2 or
CPUs 2/3 under two fixed RwLock readers. Counter units, >=99.5% scheduling,
work-count digests, binary hashes, source tags and per-leg host snapshots
are retained by the frozen runner. All timing completed before heaptrack or
subsequent test builds; no concurrent Rust compilation ran during timing.

S is registry count; K is flag/event-eligible membership count before weak
expiry and self suppression. Every leg performs max(1000,100000/max(S,1))
snapshots per worker. Medians of user instructions/cycles and task CPU follow.

| Workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| normal-s0-k0 | -1.653 | +192.097 | +60.432 | +45.082 |
| normal-s1-k0 | -0.452 | +2.103 | +6.482 | +5.882 |
| normal-s1-k1 | +0.000 | +26.115 | +26.286 | +24.119 |
| normal-s8-k0 | +1.205 | +1.751 | +0.652 | +0.599 |
| normal-s8-k1 | -3.665 | +7.623 | +6.491 | +5.319 |
| normal-s8-k8 | -1.700 | +8.509 | +26.988 | +23.563 |
| normal-s64-k0 | -0.588 | +0.499 | -2.704 | -3.468 |
| normal-s64-k1 | -1.130 | +1.319 | -1.768 | -1.156 |
| normal-s64-k64 | -1.474 | +7.441 | +22.274 | +19.951 |
| normal-s256-k0 | -0.491 | +1.425 | -3.438 | -3.406 |
| normal-s256-k1 | -0.242 | +1.635 | -3.290 | -2.920 |
| normal-s256-k256 | +0.280 | +6.799 | +23.147 | +22.963 |
| off-s256-k256 | +0.245 | +1.411 | -1.755 | -1.942 |
| absent-s256-k0 | -2.062 | -2.764 | +0.680 | +1.042 |
| expired-s256-k1 | -1.199 | +1.637 | -4.487 | -3.580 |
| self-s256-k1 | -0.714 | +1.635 | -4.241 | -4.884 |
| module-s64-k1 | +0.571 | +1.316 | -2.289 | -2.273 |
| normal-s64-k0-threaded | -2.139 | +0.446 | -3.496 | -2.394 |
| normal-s64-k1-threaded | +0.943 | +1.277 | -2.161 | -1.887 |
| normal-s64-k64-threaded | -4.888 | +6.006 | +9.983 | +8.301 |
| normal-s256-k0-threaded | +0.119 | +1.381 | -3.236 | -1.427 |
| normal-s256-k1-threaded | +0.000 | +1.593 | -3.601 | -2.169 |
| normal-s256-k256-threaded | -3.322 | +6.562 | +14.900 | +15.058 |
| normal-s8-k2 | -0.478 | +8.149 | +11.326 | +7.763 |
| normal-s64-k2 | +0.559 | +1.660 | +0.616 | -0.562 |
| normal-s64-k32 | -0.346 | +5.717 | +13.602 | +10.727 |
| normal-s256-k2 | -1.182 | +1.667 | -3.952 | -3.073 |
| normal-s256-k128 | +0.515 | +5.000 | +9.939 | +10.283 |
| normal-s64-k32-threaded | +3.125 | +8.183 | +12.627 | +14.306 |
| normal-s256-k128-threaded | +0.116 | +6.620 | +4.551 | +4.895 |
| normal-s64-k8 | +0.995 | +1.495 | +1.639 | +0.000 |
| normal-s64-k9 | +0.985 | +3.749 | +7.869 | +5.882 |
| normal-s256-k8 | -0.674 | +1.874 | -1.240 | -0.690 |
| normal-s256-k9 | -0.229 | +2.038 | +0.083 | +0.230 |

The inline cache does not repair the control cost. Full 8/64/256 CPU deltas
are +23.563%/+19.951%/+22.963%; instructions +8.509%/+7.441%/+6.799%.
Full two-reader 64/256 CPU +8.301%/+15.058%. S=K=1 costs +24.119% CPU and
+26.115% instructions. Even the full eight case adds no scratch allocation
but still regresses. K=8/9 of S=64 have CPU 0.000%/+5.882%; S=256 boundary
rows -0.690%/+0.230% amid overlapping ranges. The empty ~1ms CPU row increases
instructions +192.097%, reflecting control overhead in this short harness;
no application throughput or universal empty-registry claim is made.

Eighteen matched heaptrack pairs at 100 operations plus one correctness
snapshot confirm 101 fewer calls for S>0,K=0 (including off events), unchanged
calls for 1<=K<=8, and 101 more calls for K>8. Returned output capacity is 96*K
bytes: S=256,K=1 gives96 rather than24576; K=8 gives768; K=9 gives864; dense
K=S stays24576. Expired K=1 emits zero but retains the conservative96-byte bound.

Each borrowed entry has three references (24 bytes on this target); the inline
array has a 192-byte Rust layout; generated stack usage was not measured.
K>8 adds source-requested transient scratch of
24*(S-8) bytes alongside owned output (5952 bytes at S=256, including K=9).
These are source/layout backing calculations, not measured whole-process peak
or transitive owner memory. Profiler timing/RSS is not codec performance.

Owning unit, flag integration and doc tests, formatter and all-target clippy
pass. Fresh-eyes review found no correctness blocker and required eight/nine
boundary controls, which are included. Exact program-identity, refusal and
Port qualification would be required before adopting a future design; this
kernel is rejected on measured cost and has no runtime semantic claim.

Source tags `perf/trace-message-routes/baseline` and
`perf-rejected/dreamvm-trace/inline-message-eligibility` freeze both peers.
The historical branch label `experiment/trace-message-inline-cache` identifies
the archived private kernel;
it is absent from accepted source. The [raw packet](trace-message-inline-2026-10-14.json)
includes all thirty-four comparison rows, eighteen allocation pairs and build,
test and lint logs. This rejects the inline cache implementation. Documentation
effect is private experiment evidence; no production selector or backlog entry.
