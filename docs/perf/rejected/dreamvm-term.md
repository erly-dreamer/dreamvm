# Rejected term performance candidates

## Bounded stable merge for Hybrid schedules

**Idea:** Merge source-relative indices while nested comparisons seat roles in
unchanged entries, then apply a privately charged final permutation.

**Verdict:** reject this exact System/global optimized-libtest pair. Every
initial complete component command costs more CPU. Separate confirmations
retain +2.468% for compound/4,096/mostly-base, +8.358% for immediate/4,096/
all-overlay and +20.518% for immediate/33/mostly-base. Keep the existing
implementation without further merge threshold or scratch tuning.

**Evidence:** The [dated report](../runs/hybrid-schedule-merge-2026-10-21.md)
and [self-contained packet](../runs/hybrid-schedule-merge-2026-10-21.json.zst)
preserve the exact source patch, products' build composition and hashes,
wait4 wrapper, initial and confirmation samples, and separate resource
qualification. At width 4,096 the candidate adds 65,536 index-capacity bytes;
metadata allocation geometry also changes. RSS ranges overlap, with no
allocator-byte or memory-saving claim. This rejects the measured component
pair, not merge sorting generally, and leaves the map/list ordering finding
open. No CLI, printer, Jemalloc or whole-runtime result is established.

## Generic owned-input and activated-literal grouping indexes

**Idea:** Promote source and selected-root grouping from linear vectors to
fallibly reserved invocation-local HashMaps after a bounded prefix.

**Verdict:** reject the initial, miss-only and final compact-group forms.
Final large independent and distinct-root commands use about 21% to 59% less
child CPU, but extended shared, mixed and inline controls cost more. Jemalloc
owned shared, distinct and mixed 1,024-role controls cost +3.289% to +3.849%;
literal shared/1,024 costs +2.683% on Jemalloc and +7.200% on System. The
additional scratch and complexity do not pay for these common-path penalties.
Retain existing linear grouping, without further threshold tuning.

**Evidence:** The [dated report](../runs/owned-input-grouping-2026-10-21.md)
and [raw packet](../runs/owned-input-grouping-2026-10-21.json.zst) separate the
three frozen campaigns, ordinary observed-Jemalloc and System products, and
instrumented resource-only products. Actual rejected source patches and file
contents survive in the packet without branch or tag dependencies. Final group
builders return from 80 to 32 bytes, but composite-root entries grow to 24
payload bytes; usable index capacity is not bucket bytes or total peak scratch.
No whole-runtime gain or memory saving is established.

## Touched-index map census reset

**Idea:** Retain builder mark arrays and two touched-index vectors, resetting
only entries reached by each map's keys.

**Verdict:** reject this form. Extended ordinary System comparisons show
paired-median CPU costs of +13.218% for one synchronous map and +10.631% for
32 maps. Retain the revised monotonic-stamp form with its explicit singleton,
System allocator and retained-storage costs.

**Evidence:** The [selection report](../runs/map-census-stamps-2026-10-21.md)
and [raw packet](../runs/map-census-stamps-2026-10-21.json.zst) retain rejected
and revised products, final selector-free confirmation and separate resource
diagnostics. The touched-index code and temporary feature are deleted.

## Universal literal-origin seal index

**Idea:** Build an invocation-local first-origin table for every nonempty
trace using the existing coordinate index.

**Verdict:** reject this universal form. The confirmed single unrelated
runtime node with 1,024 origins costs roughly +59% CPU and +70% instructions.
Large-input gains do not justify that tiny-command cost. Retain the revised
structural single-actual-node scan with explicit remaining small-case costs.

**Evidence:** The [selection report](../runs/literal-origin-sealing-2026-10-21.md)
and [raw packet](../runs/literal-origin-sealing-2026-10-21.json.zst) preserve the
precursor and revised campaigns separately, including frozen source/products
and allocation-only diagnostics. The selector and retired control are deleted.
No whole-runtime or heap-footprint gain is claimed.

## All-Map Fragment head memo

**Idea:** Replace the invocation-local linear Store/binding memo with a PlanMap
from its first entry, retaining exact qualified keys and strong edge custody.

**Verdict:** reject the all-Map form. Confirmed release Term libtests cost
+4.492% child CPU at 32 independent flat heads and +4.550% CPU at 1,024
bindings, with +11.486% whole-command peak RSS in the latter. Its paired CPU
median 95% interval is +4.205% to +4.989%. These observations remain separate
from later bounded measurements.

**Evidence:** The [dated selection report](../runs/fragment-head-memo-2026-10-21.md)
and [raw packet](../runs/fragment-head-memo-2026-10-21.json.zst) retain original
source tags, ordinary System-allocator products, every A/A and A/B phase,
confirmation and separate allocation diagnostics. The bounded linear-prefix
form is selected for its large-input CPU and work bound with explicit tiny
and promotion costs; the all-Map feature and control are deleted. No selected
RSS saving or whole-runtime recovery is claimed.

## Fixed scratch for writable append

**Idea:** Replace the fitting writable append's temporary seven-word BuildVec
with an array passed through its existing tail writer. A combined variant
also replaces the inline COW seed's byte Vec with bounded 64-byte stack
scratch. Keep owner publication, writer epoch, source snapshots and charges.

**Verdict:** slower. Retain the Vec implementations. The array reduces
instructions on fitting appends but increases cycles and whole-child CPU on
the deciding integrated-source comparison. The combined variant improves
fitting append CPU but regresses the seed controls. Both experiments and their
measurement configuration are removed from production source.

**Evidence:** Measured on 2026-10-20 against the existing Vec implementations,
including the integrated module-literal heap changes. These are optimized
`dreamvm-term` release unit-test executables, not ordinary CLI products. Both
products use Rust 1.95.0 and identical default crate features; only the private
candidate test configuration differs. Source, build commands, executable
hashes, every sample and per-sample CPU snapshots are in the
[raw artifact](dreamvm-term-append-scratch-2026-10-20.json.zst).

The host is an AMD RYZEN AI MAX+ 395, pinned to CPU 8 with sibling 24 and the
powersave governor. Active workers pause builds, tests and formatting. The
final precheck observes 1.05% host activity, 0.75% on CPU 8 and none on its
sibling; no Cargo, rustc or nextest process remains. The runner records CPU
snapshots around every sample rather than inferring quietness from load
averages.

Each final row performs 262,144 appends with a 1-byte or 64-byte source, with
21 A/A pairs and 21 interleaved A/B pairs. Fitting appends reuse one populated
writer with reserved direct storage and backing capacity. Seed cases repeatedly
append to the original inline or pinned leased source, retaining and checking
the previous result separately. Each result is the source plus that iteration's
tail, and the original source remains unchanged. Setup, assertions, snapshots
and owner retirement remain inside the measured process. Digests agree in
every comparison.

User-mode instructions and cycles include the Python observation wrapper and
test executable. Child CPU is wait4 user plus system CPU for the test process;
RSS is its peak resident memory. The table compares medians, not a subtraction
of A/A noise. CPU entries are baseline/candidate milliseconds.

| Fitting-only candidate | Instructions | Cycles | Child CPU, ms | CPU change |
| --- | ---: | ---: | ---: | ---: |
| Fitting, 1 B | -7.145% | +1.782% | 57.341 / 58.437 | +1.911% |
| Fitting, 64 B | -7.149% | +1.917% | 57.254 / 58.401 | +2.003% |
| Inline seed, 1 B | -0.001% | +6.248% | 141.480 / 150.135 | +6.117% |
| Inline seed, 64 B | -0.001% | +4.620% | 160.131 / 167.075 | +4.336% |
| Leased seed, 1 B | +0.000% | +6.724% | 145.553 / 155.323 | +6.712% |
| Leased seed, 64 B | -0.003% | +6.334% | 156.305 / 165.556 | +5.919% |

The largest final A/A CPU median change is 0.161%. The repeated A/B CPU and
cycle increases exceed that control variation, including seed paths that do
not execute the fitting array. The instruction reduction alone does not
qualify this variant. The experiment does not establish the machine-level
cause of the cycle changes.

The raw artifact also retains the earlier comparisons. The combined candidate
starts with seven A/A and seven A/B pairs at 4,096 appends. Adverse seed/control
CPU results lead to 21 pairs of each phase with 64 times the work. The extended
combined run improves fitting CPU by 8.7% but increases inline-seed CPU by
0.6% to 1.1% and leased-seed CPU by 1.4% to 2.5%, against at most 0.163% A/A
CPU variation. The fitting-only variant is then measured on the original
experiment base and again after current integration is merged. The latter is
the deciding table above. These runs are retained rather than selecting the
favorable fitting-only instruction result or combined fitting CPU result.

Peak-RSS ranges overlap. Allocation counts and stack high-water marks are not
instrumented; this record claims no memory saving and no whole-runtime
recovery result. Existing fitting, growth and COW semantic tests pass after
removing the candidates, and both configurations pass full-sized correctness
smokes before measurement.

**Source:** Tag `perf-rejected/dreamvm-term/append-scratch` retains the final
fitting-only experiment and measurement harness. Its ancestors retain the
combined candidate. The fitting change replaces
`BuildVec::try_reserve_exact(7)` plus `extend` with the same seven encoded
words in an array, passed through `PreparedTermBuildTail<Words>` and the
existing `AsRef` commit writer. The combined variant additionally reconstructs
validated inline source words into `[u8; 64]` before calling the unchanged
`BinaryOwnerLease::try_seed_active_writable`. Neither adds another writer.

Historical build commands from that source:

```sh
cargo test -p dreamvm-term --lib --release --no-run
RUSTFLAGS='--cfg dreamvm_active_writable_append_scratch_candidate' \
  cargo test -p dreamvm-term --lib --release --no-run
```

The exact ignored test is
`execution_word::region_set::storage::tests::binary::measure_active_writable_append_scratch_baseline_or_candidate`.
The runner is `scripts/perf-fixed-compare.py --cpu 8 --reps 21 --peak-rss
--task-cpu wait4-total`; environment selects the workload, source byte size and
repetitions. The raw artifact retains the complete command vectors.

**Reopen when:** a changed tail writer or toolchain gives a new physical
candidate that removes the observed CPU and cycle regressions under the same
fitting and seed controls. Do not restore this array solely because it
eliminates an allocation in source.


## Message-copy field views and scheduler scratch

**Verdict:** reject the initial combined candidate. Reusing copy metadata
helps the isolated reuse cases, but the ordinary allocator CLI and the cold
compound and owning-builder controls consume more CPU. Fewer allocations or
instructions do not qualify this implementation. A simpler node-borrowing
candidate is evaluated separately; these numbers do not qualify it.

**Source and products:** measured on 2026-10-20. Control
`988aef1b95db194225e5d60b9648efed1ec908f8` adds only the observation harness to
common parent `f3e24a904014bf252906872e1a9ab19485bfe693`. Candidate
`6008c5c6ef919f23217b1de2112eb98edd38a87d` adds the shared field-reference
writer view and scheduler-local copy scratch. Both use erly
`5f1f01c08dc2b72d8aa4e69e57e91d69a022487e` and Rust 1.95.0. The original
candidate stays outside production. Tag
`perf-rejected/dreamvm-term/message-copy-field-views` retains its source.
The [raw artifact](dreamvm-term-message-copy-field-views-2026-10-20.json.zst)
contains exact build commands, executable hashes, frozen CLI fixture hashes,
wrapper source, every sample and CPU snapshots.

The host is an AMD RYZEN AI MAX+ 395, CPU 8 with SMT sibling 24, powersave
governor. Workers stop builds, tests, formatting and fixture compilation for
timing. The precheck observes 1.2% whole-host activity and idle CPU 8 and 24,
with no Cargo, rustc, nextest or OTP process. During the extended campaign,
whole-host activity averages 4.013%, including the measured workload; sibling
24 averages 0.084%. Per-sample CPU snapshots and an additional one-second load
series retain the evidence. Source-only work continues.

The first component comparison uses seven A/A pairs and seven interleaved A/B
pairs per row, 65,536 operations each. Both optimized TERM test products use
`message-copy-observation`; the candidate additionally enables the direct
TERM-only `message-copy-scratch` feature. The existing System allocation-count
facade observes this micro, not the CLI's default allocation provider.
Escaping outputs retire within the workload. The immediate path and owning
builder are controls; the latter never borrows message-copy scratch. CPU is
wait4 child user plus system time in milliseconds. Hardware instructions and
cycles include the observer wrapper; allocation counts cover the harness's
explicit internal window. Whole-process CPU also includes setup and teardown.

| Component | Instructions | Child CPU, ms | CPU change |
| --- | ---: | ---: | ---: |
| immediate cold | -0.144% | 51.240 / 50.478 | -1.487% |
| immediate reuse | -0.128% | 51.342 / 50.744 | -1.165% |
| ref cold | -5.976% | 98.495 / 92.976 | -5.603% |
| ref reuse | -16.881% | 98.704 / 80.901 | -18.037% |
| compound cold | +0.590% | 573.009 / 594.310 | +3.717% |
| compound reuse | -13.650% | 573.195 / 489.507 | -14.600% |
| refusal | -7.901% | 195.042 / 185.696 | -4.792% |
| owning | +5.406% | 165.204 / 171.446 | +3.778% |

Reuse reduces counted allocation requests from 589,824 to 131,077 for the
Ref row and from 2,883,584 to 1,114,136 for the compound row. Cold compound
allocation requests fall to 2,686,976 despite its CPU increase. The owning
control retains 196,608 requests on both sides and executes 5.406% more
instructions. These observations identify a cost in the combined writer
adaptation; they do not establish the machine-level cause of the CLI loss.

After the adverse controls, eleven further A/A and A/B pairs repeat the same
input under closer load monitoring. Cold compound CPU is 572.528 / 594.375 ms
(+3.816%), with +0.627% instructions and +0.016% A/A CPU variation. Owning
builder CPU is 165.315 / 170.363 ms (+3.054%), with +5.400% instructions and
-0.184% A/A CPU variation. A/B CPU ranges are disjoint for both controls.

The deciding whole-runtime check freezes ordinary default-allocator CLI
release products, with no allocation observation or test-observability.
Control builds with `cargo build --release -p dreamvm-cli`; candidate adds
`--features dreamvm-term/message-copy-scratch`. Both execute the same frozen
`ping_pong_bench:run/1` at 30,000 rounds, validate exact output `30000`, and
emit the same work digest. This is a bounded workload, including startup and
scratch construction/retirement, not the original 300,000-round recovery row.

| Ordinary CLI campaign | Instructions | Child CPU, ms | CPU change | A/A CPU change |
| --- | ---: | ---: | ---: | ---: |
| Seven pairs per phase | -0.130% | 6348.426 / 6516.368 | +2.645% | +0.011% |
| Five further pairs per phase | -0.127% | 6351.385 / 6418.802 | +1.061% | -0.149% |

The first A/B CPU ranges are 6338.625-6376.304 ms and
6475.378-6597.662 ms; the follow-up ranges are 6336.647-6371.624 ms and
6385.410-6459.874 ms. Every candidate sample exceeds its paired control.
The repeated loss exceeds A/A variation despite its changing magnitude.
Peak RSS also increases: first medians 143,996 / 148,296 KiB (+2.986%), then
142,980 / 150,052 KiB (+4.946%), with disjoint A/B ranges in each campaign.
These are process peaks, not VM-owned-byte or allocation-origin measurements.
All correctness digests agree. The experiment establishes no current-tip
performance standing or historical recovery.

**Reopen when:** a simpler shared writer removes the cold and owning-control
cost without restoring metadata allocation to the real copy consumers. A new
candidate needs a new matched comparison; retain this losing campaign rather
than substituting the favorable reuse measurements.

## Refined message-copy writer

**Verdict:** reject the simpler borrowing refinement too. Its ordinary CLI
uses fewer instructions but more CPU. The repeated loss does not justify
adding scratch ownership or a second writer configuration to production.
This is a separate experiment from the initial field-view rejection above.

**Source and products:** measured on 2026-10-20. Control is
`2edba4880bbfb5d44174a616f83c8f6931a0c3d6`; candidate is
`1537557269734118b53279d3b6b159512dbddab2`, retained by tag
`perf-rejected/dreamvm-term/message-copy-refinement`. Both use Rust 1.95.0
and erly `5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`. Control builds with
`CARGO_BUILD_JOBS=2 cargo build --release -p dreamvm-cli`; candidate adds
`--features dreamvm-term/message-copy-scratch`. These are ordinary CLI
release products with the default allocator and no observation features or
extra `RUSTFLAGS`. The source stays outside production.

Baseline executable SHA-256 is
`5b47bdf3b183762847bdf8b112978377f5cbda70fb4d3e9797f55e672957bbb5`;
candidate is
`22a79c4532675426d8bef5a7913d0379d522f6c6f7b11cf957be34f722f3447b`.
The [raw artifact](dreamvm-term-message-copy-refinement-2026-10-20.json.zst)
retains the freeze manifest, fixture and wrapper hashes, commands, build
and correctness logs, every sample and CPU snapshots. Candidate-source full
TERM default and scratch runs each pass 961 tests with one skipped. Both
frozen CLI products execute the same `ping_pong_bench:run/1` input at 30,000
rounds and check exact stdout `30000` followed by a newline. All work
digests agree.

The AMD RYZEN AI MAX+ 395 is pinned to CPU 8, with SMT sibling 24 and the
powersave governor. Workers stop builds, tests, formatting and fixture
compilation during timing. The precheck observes 0.938% whole-host activity
and idle CPU 8 and 24. Per-sample snapshots and continuous one-second load
records cover both campaigns. During the extended campaign, whole-host
activity averages 3.844% including the workload; sibling 24 averages 0.067%.

`scripts/perf-fixed-compare.py` first runs seven A/A and seven interleaved
A/B pairs, then twenty-one further pairs of each phase under the load
monitor. CPU is wait4 child user plus system time, including startup and
teardown. Hardware instructions and cycles also include the observation
wrapper. No allocation-count or VM-owned-byte observation runs.

| Campaign | Instructions | Child CPU, ms | CPU change | A/A CPU change |
| --- | ---: | ---: | ---: | ---: |
| Seven pairs per phase | -1.061% | 1770.119 / 1820.343 | +2.837% | -0.107% |
| Twenty-one further pairs per phase | -1.059% | 1789.677 / 1820.793 | +1.739% | +0.214% |

All seven initial pairs and nineteen of twenty-one extended pairs use more
candidate CPU. Extended CPU ranges overlap, but the median paired increase
is +1.675%, with a 95% bootstrap interval of +1.114% to +2.492%. The interval
uses 5,000 resamples, seed 20261020, and sorted order statistics 125 and 4874
(zero based). Do not subtract the A/A variation or call the loss a win based
on fewer instructions. Extended cycles increase 1.180%. Peak RSS medians are
152,368 / 154,584 KiB (+1.454%), with overlapping ranges.

**Reopen when:** a simpler real consumer removes the CPU cost in a new
matched ordinary-CLI comparison. These bounded 30,000-round measurements do
not qualify historical 300,000-round recovery or current-tip performance.

## Initial resident binary reader

**Verdict:** reject the initial combined reader. It removes temporary work
from signed, little-endian, float and UTF reads, but regresses the existing
aligned unsigned path and the arbitrary-width fallback. A corrected reader
retaining the original aligned shortcut is a separate experiment and needs
its own measurements.

**Source and products:** tag
`perf-rejected/dreamvm-term/binary-reader-initial` retains the experiment.
The [raw artifact](dreamvm-term-binary-reader-initial-2026-10-20.json.zst)
contains source and erly identities, build commands, executable hashes, every
sample, per-sample CPU snapshots and the extended one-second host-load
series. Both products are optimized default-feature TERM unit-test binaries,
without test-observability. Only the candidate uses the private
`dreamvm_resident_binary_reader_candidate` configuration. Both pass their
full TERM correctness run before measurement. These are component timings,
not ordinary CLI or historical recovery results.

The 2026-10-20 campaign pins CPU 8 on the AMD RYZEN AI MAX+ 395, with sibling
24 idle at the precheck and the powersave governor. Builds, tests and fixture
compilation stop during timing. The runner records user-mode instructions
and cycles, wait4 child user plus system CPU, peak RSS and correctness
digests. Child CPU includes test-process setup and teardown; hardware counts
also include the observation wrapper.

Seven A/A and seven interleaved A/B pairs exercise each reader case with
8,388,608 reads per sample. All digests agree. Signed/little-endian and float
cases reduce median CPU by 74.1% to 84.4%; UTF cases reduce it by 18.9% to
85.5%. The aligned unsigned control instead increases CPU by 64.292% and
instructions by 132.608%. The wide-80 fallback increases CPU by 2.096%
despite 0.545% fewer instructions. The artifact retains every case rather
than selecting only the improved operations.

Adverse controls then run twenty-one further pairs of each phase with closer
host monitoring. The aligned control increases work to 33,554,432 reads per
sample; wide-80 retains 8,388,608 reads.

| Extended control | Instructions | Child CPU, ms | CPU change | A/A CPU change |
| --- | ---: | ---: | ---: | ---: |
| Aligned unsigned | +138.077% | 266.961 / 439.451 | +64.612% | +0.025% |
| Wide-80 fallback | -0.546% | 1080.185 / 1106.686 | +2.453% | +0.042% |

Aligned A/B CPU ranges are disjoint, 266.581-267.306 ms versus
438.934-440.230 ms. Wide-80 ranges overlap, but paired CPU changes remain
positive in a bootstrap interval: median +1.853%, 95% interval
+1.275% to +2.662% (5,000 resamples, seed 20261020). Whole-host activity
averages 4.049% including the workload, and sibling 24 averages 0.177%
during the extended campaign. The additional samples support rejection
without treating an instruction decrease as a CPU win. RSS ranges overlap;
no allocation-count, VM-owned-byte or whole-runtime saving is established.

**Reopen when:** the ordinary aligned shortcut is preserved and the wider
fallback remains competitive in a fresh matched campaign. Keep the checked
integer, float, cursor and Unicode differentials; do not weaken correctness
to recover the component cost.
