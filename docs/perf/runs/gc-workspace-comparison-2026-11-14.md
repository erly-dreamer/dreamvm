# Collector workspace comparison, 2026-11-14

Reusable worker storage removes allocations from the measured warmed collection
boundary. The real Minor control uses about 6% fewer instructions and 3% to 5%
less CPU than the preceding product. The original parked-process probe improves
less than 1% against that product, and ring CPU increases 2.4%. The compiler
and footprint forecasts remain unmet. These results do not establish original
pre-C1/C3 recovery or release acceptance.

## Products and controls

| Product | Source | SHA-256 |
| --- | --- | --- |
| M7 | c24b023d6 | 1fa840b53c1a26aa03e9ed284fed7536b172ea83832be203d2c4ad55bdf62bf8 |
| Predecessor | 576dde6bc | bf0842db430082fd9518775b72f5512bb1779f981553d1098995d1aa854edec9 |
| Candidate | 98f085fa8 | 44f50c8deb90a7663b134c3d6e7bb75756d33f4d61ddf78854a3ab7a73df3987 |

These are frozen ordinary default release executables, without instrumentation,
RUSTFLAGS or profile overrides. The candidate uses Rust 1.95.0. Each CPU point
has symmetric warmups, three A/A pairs and three interleaved A/B pairs, reversing
pair order on alternate repetitions. One physical core and its unused hardware
sibling pass the activity screen under a fixed powersave governor. Builds,
tests and profiles are stopped. An unrelated BEAM service remains; this is a
reserved-core control, not a claim that the whole host is idle.

User instructions and cycles cover the executed command, including the common
measurement wrapper. Task CPU includes waited descendants. Each CPU comparison
matches complete pinned OTP 29.0.5 stdout without normalization. The maximum absolute A/A
instruction/CPU deltas are 0.022%/2.006% for the predecessor campaign and
0.058%/2.157% for M7. Per-row controls and observed ranges govern each claim.
Ranges below are conservative combinations of observed samples, not statistical
confidence intervals. Raw captures remain outside the repository.

The candidate executable is 211,852,120 bytes, versus 211,475,288 for its
predecessor. Its `.text` is 72,799,889 versus 72,546,641 bytes, an increase of
0.35%. This is a runtime allocation reduction, not a source or text shrink.

## Collection and allocation boundary

The actual scheduler worker lends cleared inert buffers through running,
parked, taskless and Rust-host collection. GC retains at most 32 KiB of input
root words, while Term shares a 256 KiB limit across trace queues, forwarding,
staging, promotion, cold patches and retained plans. Workspace backing belongs
to Other; growing process heaps retain their original allocator. Deferred
requests own their suspended marks. No mutable root reference or cold owner
enters the worker cache.

Small complete inventories keep up to 64 borrowed root seats inline. Wider
cohorts preserve their admitting allocator. The collector borrows original
input slots, stages checked rewritten words before publication, writes back
after commit, then clears the output storage. Deferred admission alone needs
an owned frozen input box. Fitting Minor staging creates no temporary RegionSet
owner. Existing Old addresses, exact roots and all relocation fault hooks remain.

A real 33-entry HAMT control goes from 500 allocation requests to zero across
100 warmed fitting Term collections. Tuple controls also report zero. The
running-scheduler law measures from before root planning through admission,
collection, original writeback and Inbox completion. Every checked boundary
after warmup has exactly zero requests, with non-vacuous coverage and verified
Minor counts and data. This does not qualify arbitrary graph sizes or the whole
BIF loop. The internal GC BIF still adds about two surrounding requests per
iteration: its atom result and completion owner.

The installed allocation provider initially bypassed the optional global
allocation counter on direct allocate/resize. Counting those entry points,
with both global and direct positive controls, prevents false-zero claims.
The counter is absent from ordinary products. First Old reservation also falls
from 4,098 to 468 physical words in the two-word-promotion/233-word-Young test;
later Minor preserves the existing Old pointer.

Release retains checked source traversal and candidate layout validation.
The independent second candidate graph reconstruction remains in tests and
debug builds. Arbitrary excluded Old roots still require exact exclusive
attribution: preserving Old storage alone cannot establish shared binary credit
or max-heap quantities. The existing two-versus-zero Old attribution law stays.

## Matched marginal results

Each value subtracts the low-input median from the high-input median and divides
by their input difference. Setup variation is therefore amplified. These are
complete loop costs, not isolated collector latency.

| Workload | Predecessor ins/unit | Candidate ins/unit | Instructions | CPU |
| --- | ---: | ---: | ---: | ---: |
| Actual Minor, Old 256 | 161,979.45 | 152,284.86 | -5.985% | -2.763% |
| Actual Minor, Old 65,536 | 161,919.61 | 151,614.99 | -6.364% | -5.240% |
| Ring hop | 39,478.14 | 39,333.58 | -0.366% | +2.399% |
| gen_server round | 301,876.90 | 300,669.87 | -0.400% | +0.543% |
| Forms compilation, million ins | 2,959.21 | 2,949.98 | -0.312% | +0.330% |
| ETF iteration, million ins | 119.450 | 119.486 | +0.030% | +0.277% |

Observed marginal CPU ranges separate for both Minor controls and for the ring
regression. gen_server, compiler and ETF ranges overlap; their median changes
do not qualify a CPU gain or loss. Minor CPU ranges are 11.916-12.589 versus
11.651-11.872 us at Old 256, and 12.058-12.299 versus 11.356-11.810 us at
Old 65,536. Ring ranges are 3.290-3.343 versus 3.355-3.408 us per hop.

The real Minor control uses 1,000/50,000 iterations with min_heap_size 262,144
and fullsweep_after 65,535. A separately returned three-word tuple remains live
in Y across every explicit Minor, alongside an Old list. At the high point,
OTP, M7, predecessor and the scratch checkpoint each report 50,001 Minors at
both Old sizes. The original Old-size ratio was already near one; this control
does not establish Young-only attribution for arbitrary excluded graphs.

Ring uses 1,000 workers and 100,000/750,000 hops; gen_server uses 10,000/300,000
rounds. Compiler points are 10/200 repetitions of the same fixed module with
30 dispatch clauses. They are neither distinct module loads nor growing function
counts. ETF points are 10/500 iterations of the retained fixture.

The historical gc_old loop's temporary allocations are eliminated by pinned
OTP's compiler. Its command includes map setup and two Full collections.
Candidate whole-command instructions at Old 65,536 fall 6.13%, but its
100/2,000-iteration slope is smaller than setup noise. The original float
control's marginal CPU is also below that noise. Neither supports the proposed
isolated GC cost or speedup. No 2.2x-3x compiler/Full-GC latency claim is made.

A separate matched M7 campaign gives cumulative standing:

| Workload | Instructions vs M7 | CPU vs M7 |
| --- | ---: | ---: |
| Actual Minor, Old 256 | -20.973% | -13.608% |
| Actual Minor, Old 65,536 | -21.306% | -16.748% |
| Ring | -15.559% | -9.712% |
| gen_server | -31.448% | -36.217% |
| Forms compilation | -16.042% | -10.911% |
| ETF | -15.163% | -0.633% |

Observed CPU ranges separate in these M7 comparisons. Compiler uses 2/22
repetitions of the same 30-clause input in this campaign. Do not mix its
whole-command values with the predecessor's 10/200 points, or multiply these
cumulative gains into a current historical-recovery claim.

## Ring CPU investigation

The ring cost remains visible and its cause is unproven. A frozen admission
checkpoint versus the final product has effectively identical instruction
counts, but about 1.2% more CPU in the final product. Earlier scratch and
admission comparisons have overlapping CPU ranges; they do not isolate one
source change as the cause. Separate campaigns are not additive evidence.

Three serialized cycle self profiles of the real three-million-hop ring have
24,000-25,000 samples each and no lost samples. Selected libc copy-PC shares
do not increase in aggregate. No caller-unwinding attribution is used. A
read-only debugger census finds exactly 60,065 complete-root admissions at
750,000 hops in both predecessor and candidate. Increasing a short run from
10,000 to 20,000 hops changes admissions from 2,065 to 2,066. This is neither
an admission on every ordinary hop nor amplified service in the candidate.
Admission counts are not completed-GC counts.

The hot packed function remains 13,322 bytes with 2,913 disassembled
instructions, but entry alignment, relocations and generated symbols differ.
This is not proof of identical callees or a unique layout cause. The cut is
retained for its qualified collector/resource benefits with this measured CPU
cost. Further slot or layout changes must reassess it against the frozen
predecessor; speculative alignment changes are not treated as a remedy.

## Parked processes and reclamation

The original 10,000-worker probe keeps a 32-element list in each worker.
Samples use forward and reverse product order, two fresh VMs per product,
identical `RUST_LOG=warn` logging, and the original BOOT/PEAK/AFTER_EXIT/DONE
stdin gates. Stdin closes after DONE, then normal exit is required. Peak PSS
per worker is the peak-minus-boot PSS divided by 10,000.

| Product | Observed bytes/worker | Median |
| --- | ---: | ---: |
| M7 | 17,316.56-17,338.37 | 17,327.46 |
| Predecessor | 16,481.48-16,482.30 | 16,481.89 |
| Candidate | 16,324.10-16,328.29 | 16,326.20 |

The candidate improves 5.78% against M7 and 0.945% against its predecessor,
missing the 8,500-11,000-byte forecast. Sampled first/last idle workers on all
products have heap_size 233, total_heap_size 233 and minor_gcs zero. They do
not exercise the first Old promotion floor. That correction cannot explain a
large gain on this workload. Initial cold growth already has no 8/16-slot
minimum, so no such policy change is credited.

PSS remains roughly 144-155 MiB above boot immediately after exit and after
15 seconds idle. That interval is not a purge-completion guarantee. Origin
arenas retain their mapped chunks. Their live hook table preserves default
purge hooks while replacing allocation and disabling extent destruction;
the empty initialization placeholder is not the live purge policy.
Live requested-byte accounting and OS residency are different quantities.

A separate two-cycle control retires 10,000 workers per cycle, waits for every
DOWN, then performs two Full collections. All products return to exactly 38
live processes after each cycle. Candidate memory(processes) is 3,062,643 bytes
at boot and 7,266,238 after either cycle; predecessor is 3,160,209 then
7,339,307 twice. These plateaus do not mean bytes return to cold boot.

An independently monitored hibernation control keeps 39 processes accounted
for. Candidate live process bytes fall from 7,271,463 after Full collection to
6,411,032 after hibernation, versus 3,071,880 at boot. Nonempty Full preserves
physical Young/cold capacity; hibernation selects live-sized backing. This
attributes only part of retained bytes to that shrink boundary. Resident arena
slots and process hash tables also retain reusable capacity after removing live
entries. The remaining bytes are not uniquely attributed by these observations.
No claim that every resident entry is instrumented or every page is returned
to the OS is made.

## Validation and replay

The source product passes all 17 integrated gate steps and all 11,149 workspace
tests, with eight slow and 166 configured skips. Real ETF refusal reproduces
a repeated-Minor livelock before repair and passes afterward with exact OTP
Minor counts. The existing embedded-Elixir owned/lent test completes under its
original profile and deadline. Physical cursor refusal now rejoins selected
rooted growth; its measured direct lower bound is checked before cold reserve.
All fault hooks, semantic admission and complete-root refresh remain.

Focused installed-provider controls, strict affected-crate lint and the direct
counter's strict-provenance Miri check pass. A broader allocator Miri attempt
was stopped in unrelated thread stress; it is not a broad Miri result. The
complete production authority still needs final integrated release acceptance.

Useful repository-owned replay commands:

```bash
cargo build --release -p dreamvm-cli --bin dreamvm
cargo nextest run -p dreamvm-term --features collection-lease-observation \
  -E 'test(warmed_fitting_hamt_minor_reuses_term_work_buffers)'
cargo nextest run -p dreamvm-sched --features test-observability \
  -E 'test(warmed_fitting_minor_collections_do_not_allocate)'
cargo nextest run -p dreamvm-sched --features test-observability \
  -E 'test(etf_decode_grows_physical_reserve_without_repeated_minor_collections)'
FIX=crates/dreamvm-test-fixtures/fixtures
"$CANDIDATE" run "$FIX/ring.beam" ring:run/2 1000 750000 \
  --pa "$FIX" --pa "$FIX/otp"
"$CANDIDATE" run "$FIX/ping_pong_bench.beam" ping_pong_bench:run/1 300000 \
  --pa "$FIX" --pa "$FIX/otp"
"$CANDIDATE" run "$FIX/subsys_etf.beam" subsys_etf:run/1 500 --pa "$FIX"
```

Use a frozen ordinary release path for CANDIDATE. Run under the established
[quiet-core procedure](../quiet-host-measurement.md), with exact OTP output and
two input points before interpreting marginal CPU. The collection law uses
committed real bytecode; its instrumented test counts are separate from release
timing. Remaining process storage and post-peak sizing belong to the
[performance plan](../../plans/otp-performance-gap-closure.md#resident-footprint)
and [Term sizing boundary](../../crates/dreamvm-term.md#collection-and-remaining-boundaries).
