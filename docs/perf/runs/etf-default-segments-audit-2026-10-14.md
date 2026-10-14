# ETF default segment preservation comparison

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

Status: Candidate rejected; duplicate-flatten finding remains open

The candidate skips the lower ordinary nonlocal/uncompressed byte flatten and
rotates a version-byte chunk into the retained segment table in bounded steps.
It retains physical payload addresses, admits complete wire width before mutation,
and preserves lower finalization's logical byte charges with per-chunk offsets
and exact-budget Pending transitions. Local/compressed paths remain unchanged.

The private `selected_encode::perf::terminal_sink` driver feeds the real lower
stream and then the consumer's bounded queue-copy algorithm (4096 bytes/32 chunks
per slice), checking generic ETF output outside timing. This isolates the owning
format/consumer copy boundary; it is not a scheduler/application benchmark.
Both source sets use default-feature release unit-test executables. CPU 2,
seven alternating A/A pairs followed by seven alternating A/B pairs, hardware
counter units and >=99.5% scheduling, host snapshots around every leg, and
matching work digests are controlled by `scripts/perf-fixed-compare.py`.
Concurrent workflow tests were active, so timing remains loaded-host evidence.

| Workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| binary-1048576 | -0.657 | -0.017 | -26.874 | -32.941 |
| binary-8 | -0.303 | -11.772 | -1.410 | -0.989 |
| compressed-4096 | +0.346 | +0.008 | +0.461 | +0.742 |
| iovec-4096 | +1.024 | -0.826 | -1.226 | -0.691 |
| local-4096 | -0.982 | +0.023 | -0.677 | +0.098 |
| small-1 | -0.430 | -20.222 | -9.963 | -9.722 |
| tuple-4096 | -0.244 | +12.602 | +4.653 | +3.820 |

The tuple control gains 12.602% of instructions and 4.653% of cycles. Source
inspection exposes an additional decisive contract problem: replacing two
terminal chunks with n+1 makes the unchanged BIF `EncodeReady` measure many more
chunks and makes `EncodeFlatten` yield at its 32-chunk visit bound. Its minimum
reduction charge per yield changes the full reduction/slicing behavior even
though lower finish byte accounting is unchanged. The benchmark does not include
that scheduler-dispatch cost, so these tuples are already worse before it.

Forty-three ETF tests and clippy passed before removal. Thirteen affected
interpreter tests over real `.beam` fixtures passed, including fun round-trips,
a live pinned-OTP duplicate-fun comparison and native-record ETF bytes. Those
checks establish output/ownership correctness, not reduction equality.
Fresh-eyes review caught the first lower byte-accounting mistake; it was fixed
before measurement, then the full consumer contract issue justified removal.

The [raw packet](etf-default-segments-audit-2026-10-14.json) retains every sample,
command, environment, digest and input count. Source tags
`perf/etf-default-framing/baseline` and `candidate` freeze both sides; the rejected
kernel is also retained as `perf-rejected/dreamvm-etf/preserved-default-chunks`.

The duplicate-copy finding remains open. The next design should complete a
version-prefixed contiguous buffer in the lower stage and move that buffer to
the BIF, retaining logical consumer charges without copying bytes again. This
avoids increasing output fragmentation. Documentation effect is implementation
experiment and maintainer evidence only; no adopted public behavior/API change.
