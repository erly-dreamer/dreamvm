# prim_buffer owned chunks

The selected producer keeps small collected binary buffers owned until the
resource chooses direct publication or accumulator copying. Inputs of at least
2048 bytes freeze immediately because they already guarantee direct append;
this sheds spare Vec capacity before another input is collected. Refused result
admission keeps the same chunks, frozen backings and original partial-commit law.
The full-cohort deferral variant was rejected separately in the
[resource rejection ledger](../rejected/dreamvm-resources.md).

The 2026-10-15 Linux x86-64 comparison used an Intel Core Ultra 9 285HX, ordinary
release BIF/resources/scheduler libraries, opt3/debug0/test=false, System
allocation and no observers. Both peers used the same real registered write
provider, committed `fun_call_test:apply_sequence/3`, exact same-VM owned inputs,
root lifetimes and byte/result/generation checks. Each of eighteen fixed-work
rows ran one warm pair, seven A/A pairs and seven pinned interleaved A/B pairs
on CPU 2 or CPUs 2–5, after a serialized quiet-host gate. All 540 records and 1620
active PMU observations validated at 100% scheduling; 1080 inactive hybrid rows
were excluded. Instructions/cycles include the wait4 Python wrapper plus child
and workers; CPU is actual child user+system time. RSS is child peak.

The maintained [workload contract](../../../crates/dreamvm-bif-erlang/benches/README.md)
identifies all input sizes, repeat counts, independent VM/resource versus shared
VM/four-home topology, partial commits and whole-command validation/cleanup.
Original one-binary cases and partial 65 perform 32 writes per process; the
64×65536 large-cohort control performs one 4 MiB write per process. Its eight
aggregate batches total 32 MiB of checked target bytes. Shared controls retain
32 MiB until all writers finish and validate one actual global FIFO. No topology
establishes application throughput or isolated copy latency.

| Case / owners | Instructions | Cycles | Child CPU | A/A CPU | Peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: |
| small8 /1 | +0.054% | +0.420% | -0.117% | +0.228% | +0.721% |
| small8 /4 | -0.048% | +0.355% | +0.458% | +0.285% | +0.497% |
| flush700 /1 | -0.123% | +0.028% | -0.050% | -0.423% | +0.533% |
| flush700 /4 | -0.145% | +0.143% | +0.110% | -0.753% | +0.139% |
| below1023 /1 | -0.519% | -0.733% | -0.719% | -0.389% | +0.385% |
| below1023 /4 | -0.494% | -0.431% | -0.348% | +0.095% | -0.519% |
| seeded1024 /1 | -0.112% | +0.173% | +0.024% | -1.255% | -0.464% |
| seeded1024 /4 | -0.177% | +0.127% | +0.233% | -0.410% | +0.339% |
| direct2048 /1 | +0.089% | +0.201% | +0.234% | -0.100% | +0.108% |
| direct2048 /4 | +0.072% | -0.145% | -0.173% | -0.756% | +1.199% |
| large65536 /1 | +0.006% | -0.092% | -0.079% | -0.019% | +0.504% |
| large65536 /4 | +0.009% | +0.110% | +0.013% | +0.098% | +0.531% |
| partial 65×8 /1 | -1.984% | -4.035% | -4.457% | +0.138% | +1.053% |
| partial 65×8 /4 | -1.991% | -1.982% | -2.216% | +0.591% | +1.847% |
| shared direct2048 /4 | +0.047% | -1.675% | -1.776% | +0.408% | +0.400% |
| shared large65536 /4 | +0.018% | -0.277% | +0.297% | -0.658% | +0.150% |
| large cohort /1 | +0.006% | +0.114% | +0.027% | -0.452% | +0.317% |
| large cohort /4 | +0.009% | +0.166% | +0.484% | +0.174% | +0.713% |

Both partial 65 rows have seven favorable pairs and disjoint instruction/cycle/
CPU ranges. The other sixteen rows have overlapping cycle/CPU ranges; observed
small positive costs and instruction shifts remain part of the trade rather
than proving parity or a general direct/shared-write gain. All RSS ranges
overlap. Selection accepts the actual small-input allocation removal and
conditional many-input gain, with explicit larger chunk storage, rather than
claiming every write improves or that process memory falls.

Separate heaptrack profiles use the exact ordinary frozen ELFs: twelve matched
small8/direct2048/partial 65 profiles at 16/32 aggregate batches, and four 64-large-
input profiles at one/two actual writes. Producer-origin slopes include all
allocations whose trace contains `PrimBufferWriteContinuation::resume`:

| Case | Allocation calls per write | Requested bytes per write |
| --- | ---: | ---: |
| small8 | 7 → 6 | 728 → 736 |
| direct2048 | 7 → 7 | 4808 → 4840 |
| partial 65×8 | 139.3125 → 74.3125 | 5188.5 → 4620.5 |

Fractional common costs are actual 32-write flush amortization. The 64-seat chunk
slab is 1024→1536 B (element stride 16→24 B), retained through continuation clear.
For one large-cohort write, producer-origin simultaneous live peak is
4321800→4322312B (+512B,+0.01185%); two writes reproduce the same 512 B increase.
Those origins include backing later held by the resource. Whole-process heap
peaks differ by about 1.7 KiB amid setup/metadata variation, versus the rejected
fully-deferred variant's roughly 2 MiB increase. These are intercepted requested
heap bytes, not allocator RSS. No profiler timing or memory-saving claim follows.

Measured source is the frozen e57c51731 source tree; exact source/build/config/
erly/tool/runtime bindings, all receipts and raw counters are preserved under
`/home/dhedlund/dream-slot-4-disk/perf/prim-buffer-guaranteed-direct-e57c51731-2026-10-15`.
Its separate sixteen-profile diagnostic sibling is
`prim-buffer-guaranteed-direct-alloc-e57c51731-2026-10-15`.
Frozen ELF SHA256 values are
`acdad1ffbab21def22b67387de34cca5c587695288d8645c1ccf35f841be9445` and
`36ab8f3c8ae9165dd20b98358e14a482f1a2c9e049f5c992329d5eb9724f56c1`.
Root and an independent reviewer recomputed the raw timing and heaptrack
counts, requested bytes and simultaneous peaks. Functional private-source
qualification includes original resource/refusal laws and the real pinned-OTP
64/65-element/late-badarg differential; canonical-cutover validation is recorded
separately from this measured pair.

The canonical cutover removes both experimental feature gates and the old
append producer/consumer. Its separate qualification passed all 393 owning
library tests (14 existing ignored workloads), seven doctests, owning all-target
Clippy, both actual scheduler Buffer/Query destination-refusal laws, and the
required pinned-OTP buffer differential (one pass, zero skips). A fresh ordinary
release build passed all eighteen reduced semantic replays, matching the
measured candidate's exact environments and digests, including the shared-home
receipts. No new performance comparison is inferred from those replays.
Source/profile/fixture/runtime bindings and the selected ELF are preserved in
`/home/dhedlund/dream-slot-4-disk/perf/prim-buffer-canonical-de6a41553-2026-10-15`;
functional command logs are in the same target's `tmp/prim-buffer-canonical-controls`.
The selected ELF SHA256 is
`79eb1c20cf25dd662f824fbe5a88458d44c17d9c455b5c0fb0658eaeaf7d15bd`.
