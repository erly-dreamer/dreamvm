# Native binary and sibling-send comparison, 2026-11-12

Bulk retained-binary decoding, first-turn native mailbox take, pressure-driven
native collection and private source-free build scratch reduce complete binary
call costs. Owned sends retain their original detached owner. Fitting sibling
PID/alias sends and monitor relationships publish through the existing route
without an owning interpreter stop, with cleanup after resident loans close.

The codec and typed-service forecasts remain unmet. The original four-scheduler
probe still costs more instructions than one scheduler. Original
[pre-C1/C3 recovery](pre-c1-c3-baseline-summary.md) remains unfinished.

## Products and method

The candidate source is 4104a37d5, ordinary default release/bench profiles.
The CLI predecessor is d27b5a2fb; the native predecessor is 3877b2f23, before
these native and routing changes. The native benchmark source is unchanged,
SHA-256 994572fc8aaeff37adbc1cfc36e734fde0a64f77e4d6469453ea1201ab446d67.
No observer feature or diagnostic instrumentation is enabled in timed products.

| Executable | SHA-256 |
| --- | --- |
| Predecessor CLI | 7877357aa893ad90ef36e74581d7ebbbb8d4570d2cf12a1547bdc6166172cd3c |
| Candidate CLI | 4b0e83bea67a307d8e58a8c011899d6965eed0f195cd23fc35f5330c5a297859 |
| Predecessor native bench | 5b872b6aa2c7fac5f2b26300051ca4347887c18563079510ad49597af034cb19 |
| Candidate native bench | b85ae4de4bc75b152d0929ae60429a2340a819eabf9492407c18e17ca807a37e |

Builds and workloads run serially. Both arms use the same reserved cores and
powersave governor. No competing compiler, test or campaign process runs during
capture. Reserved cores pass a two-second activity screen; unused hardware
siblings stay below 0.67% busy during scaling and 0.20% during native capture.
An unrelated persistent BEAM service remains, so this is not host-wide idleness.

Native runs use A/A/B/A/B ordering, one-second warmup, two-second requested
measurement, 25 samples and 10000 resamples. The table takes the median of
three predecessor means and two candidate means. It reports repeated estimates,
not a pooled latency distribution. Each capture requires the exact ten fresh
Criterion rows. Setup, service checks, sample drain and shutdown remain as in
the maintained benchmark.

## Native results

All times below are microseconds. C8 is a Criterion iteration with eight
concurrent completed calls, not one request's latency. The codec performs
request encoding/decoding and reply encoding/decoding. Owned-send timing ends
before the receiver-side drain barrier.

| Row | Predecessor | Candidate | Change |
| --- | ---: | ---: | ---: |
| Codec control | 25.724 | 25.149 | -2.23% |
| Codec copied binary 64 KiB | 1177.413 | 35.960 | -96.95% |
| Owned send small | 2.174 | 0.482 | -77.84% |
| Owned send shared binary 64 KiB | 0.484 | 0.513 | +5.95% |
| Async C8 control | 992.522 | 948.922 | -4.39% |
| Async C8 copied binary 64 KiB | 8337.517 | 1409.669 | -83.09% |
| Thread C8 control | 943.241 | 918.237 | -2.65% |
| Thread C8 copied binary 64 KiB | 8836.039 | 1382.752 | -84.35% |
| Typed service C8 control | 937.283 | 983.001 | +4.88% |
| Typed service C8 copied binary 64 KiB | 15767.761 | 2447.655 | -84.48% |

The shared-binary send difference is inside the predecessor's 27.39% range;
no reliable regression or gain is established. The typed control also varies
widely: predecessor means span 914.8-1134.0 us and candidate means span
904.2-1061.8 us. Small control differences do not establish universal home
rankings. Binary gains remain large despite typed predecessor drift.

The historical codec estimate is 1083 us, with a forecast of 15-30 us; the
candidate reaches 35.96 us. The historical typed binary C8 estimate is 24.31 ms,
with a forecast of 0.5-1.5 ms; the candidate reaches 2.45 ms. These forecasts are
not met. Both owned-send candidates fall below their forecasts, but the matched
shared-binary predecessor already does too. No delivered-latency claim follows
from these queue-facing send times.

## Review follow-up: incoming graph admission is rejected

A committed prototype at 0bb9a20a6 admits incoming graph plans to the existing
prepared tail and reserves a Fragment carrier before final publication. It
also corrects a separate public fitting-build tuple helper that previously
returned Heap placement for an incoming Fragment tuple. Direct regressions
reproduce both pre-change behaviors and cover owner/refusal, generation and
exact binary contents through repeated Minor collections with a retained Old
root. The proposed graph admission does not reach the measured host-call
boundary, however, and is withdrawn after this screen.

The ordinary prototype bench hash is
e7beca8b80c8f13990c3c564cec02495f55afdb8808d0fa02aee6021a6514836.
Its comparator is the frozen candidate bench above, not the original
pre-stage product. Same cores, governor, parameters and fresh six-row
A/A/B/A/B estimates apply. Hardware siblings stay below 0.25% busy.

| C8 row, us | Saved candidate | Graph prototype | Change |
| --- | ---: | ---: | ---: |
| Async control | 942.390 | 1046.405 | +11.04% |
| Async binary | 1402.377 | 1406.611 | +0.30% |
| Thread control | 911.763 | 910.310 | -0.16% |
| Thread binary | 1383.027 | 1381.953 | -0.08% |
| Typed control | 881.071 | 1073.718 | +21.87% |
| Typed binary | 2459.666 | 2465.682 | +0.24% |

Typed control predecessor means span 878.457-886.868 us, while both prototype
means are slower at 1046.741-1100.694 us. Async control has a larger candidate
drift; its reported median does not qualify a precise penalty. No binary gain
is established. A phase-isolated prototype profile has 41471 instruction
samples and none lost; vacancy append remains 26.32% self, ColdRecord drop
11.95%, semantic observation 8.44% and traversal bound 7.32%.

Actual off-VM calls seal their recipe, build it in private scratch, and publish
an Owned message. The receiver uses the owned Fragment importer's
ExportSelectedRoots path. Its tail record helpers omit leased binaries, its
direct binary writer accepts only inline inputs, and its append commit reports
zero new binary credit. A guard-only change cannot complete that consumer.
The [term preparation plan](../../plans/term-preparation-and-ownership.md#incoming-owned-binary-tails)
owns canonical leased-window writing, actual reused slot/generation mapping,
shared-carrier and borrowed-literal policy, exact credit overflow and the
existing fault/observer/Fragment-seat boundary. A separate mostly vacant
cold-directory collection policy belongs to collection sizing. Full compaction
of directory length does not itself promise release of peak backing capacity.

The codec control and binary rows are different request shapes. Their
10.811 us difference is not isolated binary work or proof of optimality.
The codec source does build two fresh out-of-VM owners; that source fact does
not establish an equal fixed floor across different shapes. The whole-row
forecast remains unmet. Shared-binary owned send above is 0.513 us, not a
delivered-message latency estimate.

The prototype's affected sweep reports 4234 passes, one failure and 12 skips.
The external process-scope terminal test fails once, then passes twenty exact
isolated repetitions unchanged. Its returned apply error and failure-time
close/ack/body-poll ordering are unknown. No direct incoming path is identified
for that apply setup, and no causal or baseline attribution is claimed.
The [existing lifecycle follow-up](../../process/backlog.md) keeps the original
no-body-resumption assertion and requires deterministic ordering evidence.

The retained correctness source is 072433e29, with ordinary bench hash
cd120c2f47a25b3df8584a73d826f94236a9b9e61de0937972c914abe60e7fee.
It restores the original graph installation path and retains only the incoming
purpose guard in the ordinary tuple helper. Its boundary/refusal/generation
focus passes all three controls. A fresh confirmation uses the same saved
candidate comparator and six-row A/A/B/A/B configuration:

| C8 row, us | Saved candidate | Retained tuple fix | Change |
| --- | ---: | ---: | ---: |
| Async control | 942.721 | 938.368 | -0.46% |
| Async binary | 1404.604 | 1385.300 | -1.37% |
| Thread control | 917.122 | 920.428 | +0.36% |
| Thread binary | 1383.109 | 1377.294 | -0.42% |
| Typed control | 1064.805 | 879.615 | -17.39% |
| Typed binary | 2462.957 | 2468.317 | +0.22% |

Async and typed control A/A ranges span 19.77% and 17.61%. The saved typed
control means range from 907.909 to 1067.775 us, overlapping the earlier
prototype's slower estimates. These screens do not establish a general
control gain or penalty. Binary point changes are inside their A/A ranges;
the typed binary cliff remains open. No additional retention measurement is
claimed after withdrawal: the incomplete owned binary importer remains. All
17 integrated gate steps pass on the retained source, including SDK consumer
compositions and native benchmark smoke. This does not relabel the earlier
affected sweep wholly green or complete the open lifecycle investigation.

## Original fixed-work scaling probe

The retained blindspot_probe.beam hash is
180e70fb638dff48dd2bbd0edc0908476099585cc3f2fa7a9c4fac1abdbf0a6b.
Its gs_pairs clause executes eight clients with 5000 calls each. It uses
make_ref and PID request/reply messages; it does not execute OTP gen_server's
monitor/alias/demonitor protocol. Actual OTP gen_server and explicitly pinned
sibling protocol tests qualify that separate boundary.

Each scheduler count has symmetric warmups, three A/A pairs and three
interleaved A/B pairs. Complete stdout agrees with live pinned OTP 29.0.5,
including newlines. Counters cover the complete command. CPU is wait4 user
plus system time; wall includes the perf/controller wrapper. No boot estimate
is subtracted from these whole-command numbers.

| Schedulers | Predecessor instructions, M | Candidate instructions, M | Change | Predecessor CPU, ms | Candidate CPU, ms | Predecessor wall, ms | Candidate wall, ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 9976.0 | 9982.8 | +0.07% | 892.5 | 863.4 | 939.0 | 917.6 |
| 4 | 24247.8 | 21961.8 | -9.43% | 2762.7 | 2405.5 | 1148.5 | 1096.5 |
| 8 | 16713.7 | 14454.0 | -13.52% | 1738.2 | 1438.0 | 959.2 | 854.2 |

At the large input, maximum paired A/A instruction differences are 0.022%,
0.084% and 0.598% for one, four and eight schedulers. The one-scheduler
marginal change is tiny; the multi-scheduler instruction reductions are clear.
A/A CPU differences reach 33.14% and wall differences reach 25.08%, so these
medians do not establish reliable wall scaling or precise CPU savings.

A matched 100-call-per-client control separates marginal work. Subtract its
median instructions from the 5000-call command, then divide by 39200 extra
calls:

| Schedulers | Predecessor instructions/call | Candidate instructions/call |
| --- | ---: | ---: |
| 1 | 133923.1 | 134007.4 |
| 4 | 490477.4 | 433319.5 |
| 8 | 301946.7 | 245310.8 |

Candidate four/one total instructions are 2.20x, versus the forecast below
1.35x; marginal instructions are 3.23x. Four-scheduler wall is above the
one-scheduler median. Eight-scheduler wall ranges overlap one scheduler.
The forecast of faster wall time at both larger counts is not established.
The recorded historical M7 one/four instruction figures are 7297.5M/26587.3M;
those captures are not a fresh matched historical recovery comparison.

## Residual profiles and retention

Separate instruction profiles retain exact scaling stdout, with 4941 samples
at one scheduler and 10927 at four, none lost. These include CLI startup.
At four schedulers, fragment-root-batch detach is 15.42% of instruction self
samples, detach refresh 3.77%, and sealing 1.77%; batch detach is 0.89% at one.
The remaining copy/detach boundary is material even after fitting publication
avoids the owning stop. Self samples do not establish an exact fallback census
or a complete causal decomposition.

The typed binary profile uses perf's monotonic clock and observed Criterion
start/completion markers to exclude setup and later excluded-group checks.
Its observed interval is 18.765 seconds for a requested ten-second profile;
Criterion estimates iterations from warmup rather than enforcing a wall limit.
It has 63750 instruction samples and none lost. Self samples are 28.78% vacancy
append, 13.13% ColdRecord drop, 9.23% semantic heap observation, 7.81% traversal
bound, 4.87% descriptor preparation and 4.36% draft validation. Source inspection
places these loops in full-storage construction/replacement and tracing. The
new native-pressure predicate reads committed occupancy and binary stock.
These costs belong to the remaining RegionSet collection/replacement work;
the profile does not identify every caller or prove a future speedup.

An initial DWARF capture over-collected and lost samples. Its quantitative
shares are rejected and its oversized inactive raw capture is reclaimed. The
compact phase-filtered capture above replaces it. Whole-benchmark profiles
also include excluded groups' setup, so they do not isolate the typed row.

Separate one-second RSS samples retain only the selected profiling interval:

| Home | Observed sample span | First/last RSS, KiB | Late behavior |
| --- | ---: | ---: | --- |
| Async | 12.0 s | 61624 / 61816 | Last five samples 61816 |
| Thread | 17.0 s | 60840 / 60904 | Last five samples 60904 |
| Typed service | 51.0 s | 62500 / 78108 | Last five range 78108-82356 |

Typed RSS rises in steps and then oscillates; this screen does not establish
long-run stability. RSS includes allocator, VM and host storage, not just live
binary owners. The native heap test independently checks all ten 500-message
rounds, the pressure bound and exact zero/backing after explicit Major. The
binary-vheap pressure predicate is present and covered; no leak absence or
steady-state memory improvement is inferred from peak RSS or this short screen.

## Validation and replay

All 17 gate steps pass, including external SDK compositions and native benchmark
smoke. The affected sweep reports 4229 passes, four failures and 12 skips.
One admitted literal-release GC priority fix and three fixture migrations
resolve those failures; the final focused union passes all eight controls.
The original broad run is not relabeled wholly green. Full preflight remains
reserved for integrated multi-stage acceptance.

Build ordinary products with cargo build --release -p dreamvm-cli --bin dreamvm
and cargo bench -p dreamvm-native --bench native_boundary --no-run, freeze both
executables, and stop competing workloads. Set NATIVE to the frozen bench,
CORES to reserved physical cores and SCRATCH outside the checkout. Select:

```bash
FILTER='native_boundary_codec/(control|copied_binary_64k)$|native_boundary_roundtrip_c8/(typed_gen_server|async_task|thread)/(control|copied_binary_64k)$|native_boundary_retained_send/send_owned/(small|shared_binary_64k)$'
taskset -c "$CORES" "$NATIVE" --bench "$FILTER" \
  --warm-up-time 1 --measurement-time 2 --sample-size 25 \
  --nresamples 10000 --noplot --save-baseline "$FRESH_BASELINE"
```

Repeat A/A/B/A/B with fresh baseline names. Preserve each run's estimates
before the next process. For scaling, set PROBES to the retained probe directory
and run both frozen CLIs through scripts/perf-fixed-compare.py with --reps 3,
--peak-rss, --task-cpu wait4-total and complete --expected-stdout. Use identical
arguments, substituting S=1,4,8 and N=100,5000:

```text
erl +S S:S -noshell -pa PROBES -eval 'blindspot_probe:run(gs_pairs, 8, N), erlang:halt(0).'
```

Generate the oracle through pinned erl with -pz PROBES. An external copy of
the fixed-work controller adds only whole-command elapsed observation; it does
not change workload, output checks or hardware counters. Keep raw captures
outside the repository. Profile separately and filter the native interval by
Criterion markers on the same monotonic clock before attributing hot symbols.
