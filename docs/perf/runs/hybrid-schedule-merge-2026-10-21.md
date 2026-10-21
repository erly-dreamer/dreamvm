# Hybrid schedule merge rejected

Reject this exact bounded stable-merge candidate against its feature-off
System/global component baseline. Every measured initial command costs more
child CPU. Separate confirmations retain the losses, including the largest
compound mostly-base case. The added scratch and state do not justify this
form. This is not a general lower bound for merge sorting, a printer timing
result, or a current-runtime performance claim. The remaining map/list
ordering finding stays open.

## Products and complete consumer

Both frozen products use DREAM `c9b12049d3fad7b8a8c392b452891b716664e9e4`,
source tree `0b7468d689a6157339c272e9c2f74e7636fb5150`, based on
`3a6e44e9afe16e7724d83c2393f2b03938782b00`, and erly
`76b9f48a2cfbeb146241be1eaab4dcd58ecaa6f4`. These are optimized Term
libtest executables (`test=true`), not ordinary CLI or observed-Jemalloc
products. Rust is 1.95.0, LLVM 22.1.2, on x86_64 Linux. Both use opt-level 3,
no debug assertions and no overflow checks, with Rust's default System/global
allocator composition. All dependency compilation units have identical
profiles and features. Only direct Term `hybrid-schedule-merge` differs.
No facade forwarding, allocation-count or collection-observation feature is
selected.

```text
cargo test -p dreamvm-term --release --lib --no-default-features --no-run --message-format=json
cargo test -p dreamvm-term --release --lib --no-default-features --no-run --message-format=json --features hybrid-schedule-merge
```

Builds are serialized with `CARGO_BUILD_JOBS=2`; each ELF is copied before
the next build. Exact argv, safe relevant environment, Cargo profiles/features,
full Cargo JSON and stderr, source binary patch, compiler identities and
smoke logs survive in the [compressed packet](hybrid-schedule-merge-2026-10-21.json.zst).
The source patch retains the actual candidate and private producer/consumer
fixture without depending on a surviving experiment branch. ELF contents are
omitted; their original hashes and sizes remain in the build record.

| Frozen ELF | SHA-256 |
| --- | --- |
| Baseline | `54d09f8cd6aa4494660eae36db2cb8421465d47c30be0741347a519307384fd9` |
| Candidate | `953188b035affcebdea28961de6d29bd43ceaa8186f411e5d5a7f9a1a61335db` |

The candidate retains discovery-order entries while bottom-up stable merge
orders source-relative indices. Existing semantic comparisons seat roles in
the original entries. Both index buffers reserve fallibly before progression;
initialization, index writes, inverse-permutation construction and final entry
swaps consume private work. Equal keys still refuse as `SourceChanged`.

The private `map_update_ordered_hybrid_wide_real_consumer` test constructs real
RegionSet Hybrid descriptors and asserts actual base/overlay widths. Import
or spawn normalization cannot erase the target representation. `base` means
one overlay association with the remainder in the Store; `overlay` means an
empty Store with every association in the overlay. Immediate keys are Small
integers; compound keys are distinct one-association nested maps. Each
repetition constructs the complete case, compares all results against an
independently assembled complete Store, then checks a same-size control whose
maximum key has a different value. Owner construction, both comparisons,
assertions and retirement remain inside each measured process. Work digests
agree for all compared legs. Repetitions rebuild the owner and workspace;
there is no cross-repetition comparison-state reuse.

## Method and host

Before fixed timing, a separate baseline-only calibration chooses each row's
repeat count. The calibration transcript is preserved separately and is not a
performance sample. Initial commands run one warm leg per product, then seven
alternating A/A and seven alternating A/B pairs. Separate confirmations run
eleven pairs of each kind on unchanged operands and repeat counts. Phases are
not pooled. Direct ELF invocation uses the exact test filter, `--exact`,
`--nocapture` and `--test-threads=1`; observation is unset. The private repeat
control applies per selected case, or every case if selection is unset. Timing
always selects one case; untimed smoke selects the whole matrix with one
repetition. This is a deliberate benchmark work control, not a production bound.

The AMD RYZEN AI MAX+ 395 host uses Linux 7.1.6-arch1-1 and perf 7.1.1-1.
The saved pre-campaign topology identifies CPU 8, sibling 24 and powersave;
orchestration is pinned to CPU 0. Agents hold builds, tests and formatting;
per-row process guards reject Cargo, Rust compiler, Clippy, nextest, linker
and OTP/compiler processes. Initial one-second monitoring includes
calibration and timing: endpoint busy fractions are 3.988% whole-host,
98.442% CPU 8 and 0.115% CPU 24. Confirmation is 3.938%, 99.298% and 0.054%.
Initial 1/5/15-minute load ranges are 0.52-2.46, 1.23-1.60 and 2.13-2.32;
confirmation ranges are 1.05-1.47, 1.40-1.47 and 2.02-2.07. These include
workload occupancy. Raw per-sample CPU snapshots and monitor/process series
remain in the packet; sampled process lists cannot exclude every brief
unrelated task.

CPU below is ELF-child wait4 user plus system time and excludes the Python
wrapper. Perf user instructions, cycles and separately retained perf task-clock
inherit the wait4 wrapper and child. The packet preserves both exact harness
sources and SHA-256 values, including `perf-peak-rss.py`; it is not enough to
preserve the outer measurement driver alone.

The table's CPU, instruction and cycle changes compare product medians.
Paired CPU separately takes the median of same-repetition B/A percentages,
with a 95% percentile bootstrap interval from complete pairs (20,000 resamples,
seed 20261021 independently per row, linear percentile interpolation). A/A is
not subtracted. Intervals are descriptive; small samples, shared-host effects
and multiple rows limit inference, without a multiple-comparison correction.
Exact count/time medians and all samples are in the packet.

## Initial fixed commands

Positive changes cost more. CPU medians are milliseconds, baseline/candidate.
Parenthesized work counts are complete case repetitions per ELF invocation.

| Case (work) | CPU ms A/B | CPU | Paired CPU median [95% CI] | A/A CPU | Instructions | Cycles |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 2-immediate-base (7285) | 210.449 / 226.932 | +7.832% | +7.806% [+7.464, +8.114] | -0.157% | +11.316% | +7.596% |
| 2-immediate-overlay (9917) | 270.478 / 296.027 | +9.446% | +9.163% [+8.855, +9.679] | -0.024% | +13.040% | +9.190% |
| 2-compound-base (4106) | 288.986 / 298.957 | +3.450% | +3.317% [+2.937, +3.721] | +0.309% | +4.857% | +3.366% |
| 2-compound-overlay (4556) | 298.303 / 310.562 | +4.110% | +3.967% [+3.741, +4.197] | +0.201% | +5.154% | +3.946% |
| 16-immediate-base (812) | 281.962 / 309.165 | +9.648% | +9.493% [+9.170, +10.080] | +0.182% | +12.683% | +9.330% |
| 16-immediate-overlay (1196) | 274.304 / 310.870 | +13.330% | +13.330% [+13.100, +13.972] | +0.243% | +18.284% | +12.851% |
| 16-compound-base (267) | 298.778 / 306.712 | +2.655% | +2.763% [+2.361, +2.783] | +0.052% | +4.740% | +2.471% |
| 16-compound-overlay (367) | 294.172 / 312.926 | +6.375% | +6.435% [+6.004, +6.648] | +0.113% | +6.594% | +6.201% |
| 33-immediate-base (330) | 295.113 / 357.533 | +21.151% | +21.168% [+20.969, +21.337] | +0.424% | +23.542% | +20.512% |
| 33-immediate-overlay (536) | 290.187 / 348.519 | +20.102% | +20.191% [+19.955, +20.376] | -0.209% | +25.945% | +19.503% |
| 33-compound-base (106) | 301.063 / 339.610 | +12.804% | +12.838% [+12.230, +13.054] | -0.014% | +13.658% | +12.363% |
| 33-compound-overlay (148) | 299.987 / 345.526 | +15.180% | +15.238% [+15.133, +15.306] | -0.172% | +14.619% | +14.836% |
| 256-immediate-base (25) | 271.618 / 293.717 | +8.136% | +8.089% [+7.951, +8.574] | -0.167% | +9.524% | +7.863% |
| 256-immediate-overlay (53) | 302.158 / 337.227 | +11.606% | +11.539% [+11.388, +11.790] | +0.125% | +16.707% | +11.146% |
| 256-compound-base (9) | 301.150 / 311.414 | +3.408% | +3.366% [+3.072, +3.776] | +0.032% | +4.565% | +3.248% |
| 256-compound-overlay (13) | 282.035 / 301.971 | +7.069% | +6.956% [+6.850, +7.563] | -0.068% | +6.399% | +6.879% |
| 1024-immediate-base (6) | 330.596 / 356.610 | +7.869% | +7.936% [+7.745, +8.209] | +0.018% | +9.204% | +7.711% |
| 1024-immediate-overlay (11) | 299.899 / 334.366 | +11.493% | +11.488% [+11.234, +11.714] | +0.103% | +16.205% | +11.116% |
| 1024-compound-base (2) | 335.343 / 346.304 | +3.269% | +3.209% [+3.070, +3.237] | +0.123% | +3.879% | +3.144% |
| 1024-compound-overlay (3) | 322.814 / 342.891 | +6.219% | +6.257% [+6.021, +6.709] | +0.224% | +5.683% | +6.099% |
| 4096-immediate-base (1) | 275.308 / 293.122 | +6.471% | +6.441% [+6.256, +6.794] | -0.112% | +7.467% | +6.342% |
| 4096-immediate-overlay (3) | 394.054 / 427.164 | +8.402% | +8.540% [+7.978, +8.573] | +0.055% | +14.241% | +8.249% |
| 4096-compound-base (1) | 833.774 / 854.820 | +2.524% | +2.550% [+2.247, +2.623] | +0.070% | +3.460% | +2.462% |
| 4096-compound-overlay (1) | 545.482 / 576.107 | +5.614% | +5.604% [+5.428, +5.776] | -0.013% | +4.936% | +5.548% |

Every initial paired CPU interval lies above zero. Instructions and cycles
also increase in every initial command. A/A product-median CPU changes range
from -0.209% to +0.424%.

## Separate confirmations

The following rows retain their original work counts; they do not replace or
pool the initial samples.

| Case (work) | CPU ms A/B | CPU | Paired CPU median [95% CI] | A/A CPU | Instructions | Cycles |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 4096-compound-base (1) | 831.102 / 851.616 | +2.468% | +2.470% [+2.369, +2.694] | -0.070% | +3.461% | +2.367% |
| 4096-immediate-overlay (3) | 393.051 / 425.901 | +8.358% | +8.476% [+8.083, +8.764] | -0.011% | +14.241% | +8.173% |
| 33-immediate-base (330) | 296.206 / 356.981 | +20.518% | +20.625% [+20.302, +20.964] | +0.015% | +23.541% | +19.898% |

The confirmations preserve the losses beyond their A/A variation. Bounded
physical steps remain a source-level property, but they do not establish
measured latency savings or justify retaining this extra algorithm and state.
No observed-Jemalloc follow-up is needed to reject this exact System component
candidate. This does not rule out a different complete-consumer design.

## Resources and qualification

Whole-child RSS ranges overlap in every initial and confirmation row. Initial
median changes range from -1.598% to +0.575%. Confirmation medians are
23,608/23,360 KiB for compound/4096/base, 14,184/14,048 KiB for
immediate/4096/overlay and 14,052/14,048 KiB for immediate/33/base.
These observations establish no memory saving.

Separate opt-level-1 correctness/diagnostic runs report schedule size growing
from 952 to 1,064 bytes. Actual schedule Vec capacity changes from four to one,
so retained metadata capacity is 3,808 versus 1,064 bytes. At width 4,096,
entry capacity is 327,680 bytes on both sides; the candidate adds 8,192 index
slots (65,536 bytes), making named entry/index buffers 393,216 rather than
327,680 bytes. These are actual retained capacities, not allocator usable size,
allocation counts or whole-workspace peak. Total allocator bytes and counts
are unknown. The metadata capacity change also prevents attributing small-case
results solely to the ordering loop.

Fresh source reviews find no blocking correctness issue. Focused checks cover
non-involutive permutation cycles, roles seated during comparison, collection
with pending comparison, duplicate-key refusal, mutual cycles and shared DAGs.
Both feature configurations pass the complete wide matrix with repeated full
checks and matching digest `9657113232925928189`. Final strict Term Clippy
(lib and tests, warnings denied) and the final cycle/GC check pass; touched
Rust sources are formatted. The final frozen release ELFs both pass untimed
full-matrix smoke with digest `10333387672757554693`. The packet labels the
focused checks and capacity observations as conversation-reported summaries,
not preserved raw test transcripts; release build and smoke logs are verbatim.
No workspace gate, preflight, ordinary printer timing, normal observed-Jemalloc
or whole-runtime qualification is claimed.

Reject and remove the experiment while preserving its exact patch and
evidence here. The remaining production ordering and consumer-design work
continues under its existing plan; this report neither closes that finding
nor selects a future printer implementation.
