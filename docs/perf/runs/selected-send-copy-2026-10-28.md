# Selected-send cost and qualification, 2026-10-28

The initial selected-send copy-accounting and ordering cut increases CPU
against its borrowed-context parent. Later rootless process-BIF and compact
construction cuts reduce gen_server work. Each comparison below names its
frozen product; none establishes original recovery or complete S3 acceptance.
The earlier native comparison also retains unresolved regressions.

## Products and method

The CLI parent is the borrowed-context product
`f56b56c8c0d61648f952926b1a6b91f4eb645c74`. The selected-send CLI is
`f8d9a68491e6becf814bc4d4b1ba8077591adafe`.
Both use erly `28b5acf58fdad2925a9443cb035a42e8a4ac2ecb`, Rust 1.95.0,
OTP 29.0.5 and Elixir 1.20.3-otp-29. CLI builds use default features and
`cargo build --release --locked -p dreamvm-cli --bin dreamvm`, without
profiling flags or profile overrides.

Native executables use those same runtime sources and
`cargo bench --locked -p dreamvm-native --bench native_boundary --no-run`.
The shared untimed smoke-check correction verifies reply variant, sequence and
every binary byte. It is applied to both benchmark sources; the timed loops,
manifests and lockfile are identical. The candidate includes that benchmark
change from `9ba488c58125b508bec40ea6fd220314ab28649f` after the CLI source. Its additional changes are docs
and the smoke check.

| Executable | SHA-256 |
| --- | --- |
| Parent CLI | `c15394db7c7c72f70b859cd118fae3ce01073a5575ee030ed682a2f15ab317e5` |
| Selected-send CLI | `8434d217efcbeea9621aec9a0fe20b727ac7fb74a1574f42c713a5beedf957a1` |
| Parent native benchmark | `4968ebc39810daa5f41fc3c41d7751307f28d03f8f425c007123e42b41ff7b29` |
| Selected-send native benchmark | `8f6e722605775d45777a28fca249b3d92311b096beb023a1fa8a2c3f508fd957` |

CLI comparisons use the same frozen BEAM inputs and manifest as the
[previous refresh](runtime-cost-refresh-2026-10-27.md#frozen-products-and-inputs).
Each invocation matches complete pinned-OTP stdout and exits successfully.
The existing fixed-work comparator uses symmetric warmups, A/A controls,
alternating A/B pairs, `--task-cpu wait4-total`, `--peak-rss`, and a 90-second
process deadline. Hardware-counter coverage is 100%. CPU includes child startup
and shutdown; user instructions include the common wrapper. Ranges are observed
sample minima and maxima, not confidence intervals.

Builds, tests and other workloads stop before comparisons. CLI work uses one
verified core and a separate control core; native work uses the same five
verified physical cores for both products. SMT siblings stay quiet and the
powersave governor remains unchanged. Captures and host details stay outside
the repositories. Follow the [quiet-host procedure](../quiet-host-measurement.md)
for replay.

## CLI comparison

The initial five-pair screen finds CPU increases of 3.487% for ring and 1.866%
for gen_server. Additional independent campaigns use seven A/A and A/B pairs
for ring and three for gen_server. Their CPU ranges remain disjoint:

| Original command | Parent CPU ms (range) | Selected-send CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| `ring:run(1000,750000)` | 3,416.723 (3,392.617-3,448.309) | 3,510.770 (3,476.803-3,544.532) | +2.753% | +0.712% |
| `ping_pong_bench:run(300000)` | 15,431.161 (15,350.959-15,664.939) | 15,902.639 (15,752.935-15,917.721) | +3.055% | +0.476% |

Repeat A/A CPU median differences are +0.320% and +0.016%, respectively.
Instruction ranges are also disjoint in the more expensive direction.
All ring and gen_server A/B pairs in both campaigns have higher candidate CPU.

The short `fib:fib(1)` control has overlapping CPU ranges (151.728-155.648 ms
parent, 147.759-151.773 ms candidate); its -2.324% median is near the A/A
-1.777% drift and does not qualify a CPU gain. Its instruction median is
0.0266% lower. Command peak RSS rises on this control too:

| Command | Parent peak RSS MiB | Selected-send peak RSS MiB |
| --- | ---: | ---: |
| Ring repeat | 194.88 | 214.84 |
| gen_server repeat | 165.15 | 185.70 |
| Short control | 134.52 | 156.01 |

A separate real BEAM probe prints readiness and waits for two seconds. Three
alternating parent/candidate pairs inspect mappings 200 ms after readiness.
Most of the difference is in the executable's file-backed mappings: roughly
8 MiB more read-only residency and 12-14 MiB more executable residency.
Anonymous memory differs by much less. The corresponding ELF load segments
grow only about 1.4 MiB combined. Equalizing file-cache warmth does not remove
the gap. Section order also changes. These observations distinguish image
residency from heap growth, but do not establish whether different startup
touches or mapping/layout effects cause it. Command peak RSS is not population
density or proof of retained message owners.

## Native boundary

Each native row times a batch of eight concurrent complete calls using one VM
scheduler and four Tokio workers. VM construction, service spawn and shutdown
are outside timing. The control carries a sequence; the other shape adds
65,536 bytes of `0xA5`. Untimed checks validate complete replies across raw and
typed services, Async, Thread and Fiber. Timed calls check successful completion
and decode, without repeating the byte comparison.

Two A/A pairs precede five alternating A/B pairs. Each invocation has a fresh
Criterion output directory, 100 samples, three-second warmup, five-second
measurement target and a 180-second process deadline. Values below are medians
of each invocation's mean batch estimate, in milliseconds. They are not
single-request latency or fixed-work CPU. A/A median changes range from -2.093%
to +1.286%. Separated ranges support the listed losses; overlapping ranges
remain inconclusive.

| Home and shape | Parent batch ms | Selected-send batch ms | Change | Observed ranges |
| --- | ---: | ---: | ---: | --- |
| `async_task/control` | 1.7520 | 1.7920 | +2.281% | overlap |
| `async_task/copied_binary_64k` | 6.2504 | 6.3102 | +0.957% | overlap |
| `fiber/control` | 1.3843 | 1.4238 | +2.853% | separated, loss |
| `fiber/copied_binary_64k` | 8.9836 | 9.2851 | +3.356% | overlap |
| `raw_gen_server/control` | 5.7788 | 6.2586 | +8.304% | separated, loss |
| `raw_gen_server/copied_binary_64k` | 6.2933 | 6.7530 | +7.305% | separated, loss |
| `thread/control` | 1.7448 | 1.7821 | +2.138% | overlap |
| `thread/copied_binary_64k` | 6.4107 | 6.2411 | -2.646% | overlap |
| `typed_gen_server/control` | 6.0652 | 6.5323 | +7.702% | separated, loss |
| `typed_gen_server/copied_binary_64k` | 16.5716 | 17.4966 | +5.582% | separated, loss |

These off-VM calls use channel aliases for replies. The RustHost paid-copy
preparation branch applies to local PID and process-alias destinations, so
these rows do not isolate that branch or complete local-request qualification.
No native row qualifies a gain here.

Replay the CLI comparator with the frozen executables, inputs and complete
oracle output as in the previous refresh. For native work, freeze both bench
executables, set separate external `CRITERION_HOME` and on-disk `TMPDIR` for each
leg, and alternate the products under the same verified core set:

```bash
"$BENCH" --bench   '^native_boundary_roundtrip_c8/[^/]+/(control|copied_binary_64k)$'   --noplot --sample-size 100 --warm-up-time 3 --measurement-time 5
```

## Historical reference and next work

A separate five-pair comparison against the coherent historical reconstruction
uses the same fixed CLI commands, full current-OTP output and CPU method:

| Command | Historical CPU ms | Selected-send CPU ms | CPU ratio | Instruction ratio |
| --- | ---: | ---: | ---: | ---: |
| Ring | 866.479 | 3,502.747 | 4.043x | 3.981x |
| gen_server | 2,966.303 | 15,904.101 | 5.362x | 3.949x |

Both CPU and instruction ranges are disjoint, with higher current cost.
The [preserved pre-C1/C3 reference](pre-c1-c3-baseline-summary.md) remains the
recovery target. This reconstruction uses the historical source, toolchain,
features and embedded runtimes described in the previous refresh; it is not the
original August executable. Whole-child CPU does not replace original
startup-subtracted counters, wall, native, density or scaling metrics. This
campaign refreshes two historical rows only.

Existing operation laws pass with about 5.98 dispatcher runs, 3.87 owning
settlements and 62.9 allocator calls per simplified gen-call round on the
frozen selected-send source above. Those diagnostic counts use the optimized test profile;
they are not the ordinary CLI timings above or a matched allocation delta.
The remaining complete-call target is two slots, zero requested settlements
and at most 52 allocations. Attribute actual process-BIF and copy misses, then
finish their existing terminal and ordered-consumer boundaries. Preserve
copy-debit correctness, pending MONITOR publication, alias fold, trace order,
refusal and once-only retirement.

The integrated gate passes for the joined source. All failures found by the
workspace sweeps pass focused reruns, including the final two under workspace
features. The native smoke target passes all ten rows. Final full green DREAM
and erly preflights, broader request/heap/scaling qualification and original
benchmark recovery remain required.

## Rootless process-BIF results

A later product completes eligible synchronous rootless process-BIF results
inside the dispatcher. Its empty-Action retirement uses the existing guarded
arrival claim; new local monitor origins keep target publication ordered with
the later message. Fallback retains the original completed invocation, and
successful construction refreshes Young occupancy. Specialized bounded-cons
growth remains separate.

The candidate is DREAM `80c1e367f7dfa6db56fd3459679174ecb7969202`, ordinary CLI
SHA-256 `269f59047aa83c2f9362a2c14352a6f0ec62520ae9e5012064ad3bd51bb99c1f`.
Its parent is the selected-send CLI above. Tools, features, frozen inputs,
output checks and CPU method are unchanged. Five A/A and five alternating A/B
pairs produce:

| Original command | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| `ring:run(1000,750000)` | 3,518.334 (3,512.454-3,531.498) | 3,550.327 (3,525.418-3,576.658) | +0.909% | +0.025% |
| `ping_pong_bench:run(300000)` | 15,764.876 (15,416.373-15,807.207) | 14,024.875 (13,825.991-14,196.671) | -11.037% | -5.807% |

Gen_server CPU and instruction ranges are disjoint in the improving direction;
all five paired CPU observations improve. A/A CPU median drift is +0.350%.
Ring CPU ranges overlap. A larger independent seven-pair ring repeat also
has overlapping ranges: +0.566% CPU median, +0.028% instructions and -0.126%
A/A CPU drift. There is no qualified ring CPU change. Its tiny instruction
increase is consistent across the two comparisons.

Command peak RSS medians in the first comparison are 208.60 to 216.95 MiB
for ring and 178.66 to 189.67 MiB for gen_server. The earlier mapping probe
compares different frozen products and does not establish the cause of this
later product's RSS change. Density remains unqualified.

A separate three-pair historical gen_server comparison costs 14,148.612 ms
CPU against 2,979.495 ms, or 4.749x; instructions cost 3.720x. CPU and instruction
ranges remain disjoint in the more expensive direction. The historical A/A
CPU drift is -0.183%. This is a direct measurement of the later product, not a
multiplication of gains from separate campaigns. No other historical row or
native benchmark is refreshed for this product.

The simplified gen-call test control now uses about 2.08 dispatcher entries,
0.06 operand settlements and 60.6 allocations per round, with its recurring
process-BIF and selected-send stops removed. These optimized-test counts are
separate from the original CLI benchmark above. The cut passes 161 interpreter
library tests, 56 affected scheduler controls, strict owning lint and both
independent source reviews. Full S3 allocation/resource and final release
acceptance remain open. The subsequent compact construction batch is measured
separately below; it is not part of this frozen product.

## Compact result construction

The compact-construction product carries source-free scalar and cold leaves
through preparation, transfer, fitting and complete-root growth without graph
bookkeeping arrays. It retains the canonical writer and original guarded
payloads through fallible work. Structural and rooted builds keep their graph
path. This batch also removes single-record slot bookkeeping allocations.

The frozen candidate is DREAM `7365cf52dc562ff116a8f7c5cf007e417615f436`,
ordinary CLI SHA-256
`2979e3527f49494f84b8fc0689433b0c49933f73ca1ebfccff18e44d34deb091`.
Its parent is the rootless process-BIF executable above. Toolchain, features,
inputs, output checks, CPU method and counter coverage are unchanged.

An initial five A/A and five alternating A/B pairs show gen_server CPU median
-2.075% and instructions -3.387%. Ring CPU median is -0.957%, with overlapping
ranges. An independent seven-pair repeat gives:

| Original command | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| `ring:run(1000,750000)` | 3,615.398 (3,588.249-3,640.913) | 3,599.796 (3,579.688-3,636.448) | -0.432% | +0.011% |
| `ping_pong_bench:run(300000)` | 14,023.462 (13,914.032-14,187.528) | 13,790.281 (13,628.632-14,067.031) | -1.663% | -3.387% |

Gen_server instructions decrease by the same amount in both campaigns, with
disjoint ranges. Ten of twelve paired CPU observations improve, and both
campaign medians are lower, but CPU ranges overlap. The evidence supports
reduced instruction work and suggests a modest CPU benefit without qualifying
a precise CPU percentage. Ring CPU remains unqualified; its tiny instruction
increase repeats. A/A CPU median changes in the repeat are +0.206% for ring
and -0.406% for gen_server. The measured core's SMT sibling stays below 0.55%
busy during the A/B samples.

Repeat command peak RSS medians are 194.45 to 194.30 MiB for ring and 170.20
to 169.56 MiB for gen_server. Ranges overlap; no footprint or density gain is
qualified. Earlier mapping observations describe different frozen products.

A direct three-pair comparison against the coherent historical reconstruction
uses the same workloads and method:

| Command | Historical CPU ms | Candidate CPU ms | CPU ratio | Instruction ratio |
| --- | ---: | ---: | ---: | ---: |
| Ring | 798.752 | 3,593.388 | 4.499x | 3.982x |
| gen_server | 2,956.053 | 13,814.712 | 4.673x | 3.594x |

CPU and instruction ranges remain disjoint in the more expensive direction.
Historical A/A CPU drift is +0.214% for ring and -0.272% for gen_server. These
are direct comparisons in this window, not ratios derived from earlier
campaigns. Other historical rows, original startup-subtracted metrics, native
workloads, scaling and density are not refreshed here.

The simplified gen-call diagnostic reports about 42.1 allocations per round,
and its regression now enforces the original ceiling of 52. Optimized-test
allocation counts are separate from ordinary-release CLI timing. TERM tests,
affected GC/scheduler controls, strict owning lint, independent source reviews
and all seventeen integrated gate stages pass. The workspace sweep runs
10,948 tests with 10,947 passing and one fixture failure. The fixture used the
specialized cons installer for an immediate scalar; its corrected general
builder setup preserves all rollback assertions and passes the exact workspace
feature composition. That test-only correction is published after the frozen
measurement source. This is the sweep plus its focused correction, not a
second full green sweep. Final DREAM/erly preflights and full acceptance remain
open. Scalar tuple-copy staging and singleton publication are addressed by
the later product below.


## Scalar tuple copy and cold ACCEPT storage

The later product retains the scalar tuple source through the canonical copy
writer and preserves single-root Fragment and literal custody at publication.
Cold classic ACCEPT preparation is admitted into its existing retirement owner
only after listener and input qualification.

The candidate is DREAM `320db854394164e9d5d0167d9d6b0dcaebeadcdb`, ordinary
CLI SHA-256
`b246f976eb251e1b5120ebb4c8ac28b9647979c748769b805d3427f6a7780201`. Its
parent is the compact-construction product above. Toolchains, default build
features, frozen fixtures, complete pinned-OTP output checks and fixed-work
method are unchanged.

The initial screen uses five A/A and five alternating A/B pairs per command.
CPU is whole-child user plus system time; instruction counts include the common
wrapper. Hardware-counter coverage is 100%. These are five selected commands,
not the complete historical basket.

| Command | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| Ring, 1,000 x 750K | 3,501.770 (3,492.687-3,506.451) | 3,453.483 (3,428.710-3,457.841) | -1.379% | -2.438% |
| gen_server, 300K | 13,760.530 (13,700.646-13,888.596) | 13,760.803 (13,562.295-13,804.713) | +0.002% | -0.146% |
| ETF, 500 | 4,509.852 (4,508.511-4,546.963) | 4,539.557 (4,537.661-4,547.342) | +0.659% | -0.014% |
| Short append, 5M | 175.868 (171.564-177.150) | 174.759 (171.565-180.600) | -0.631% | -0.009% |
| External call, 5M | 205.909 (204.118-207.098) | 206.113 (201.396-207.366) | +0.099% | +0.149% |

An independent seven-pair repeat of the three longer commands gives:

| Command | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| Ring | 3,514.695 (3,498.763-3,546.379) | 3,459.403 (3,434.685-3,525.017) | -1.573% | -2.442% |
| gen_server | 13,746.459 (13,612.534-13,752.204) | 13,708.161 (13,545.961-13,774.796) | -0.279% | -0.146% |
| ETF | 4,509.104 (4,498.209-4,541.476) | 4,538.899 (4,536.740-4,551.658) | +0.661% | -0.014% |

Ring CPU improves in all twelve pairs across both campaigns, though the repeat
ranges overlap. Its instruction ranges separate in both. Gen_server CPU
ranges overlap in both, while instructions decrease with separated ranges.
ETF is slower in eleven of twelve CPU pairs; the repeated median increase
under quieter conditions indicates a small cost, although overlapping ranges
do not qualify a precise percentage. ETF instruction ranges separate in the
improving direction. Repeat A/A CPU changes are -0.157%, +0.522% and -0.113%
for ring, gen_server and ETF. The measured core's SMT sibling reaches at most
1.11%, 0.44% and 0.44% during their A/B samples, respectively.

Ring command peak RSS ranges decrease without overlap in both campaigns; this
is a short-command peak, not population density. The other commands do not
inherit a result from the repeat.

A separate direct historical comparison uses three A/A and three alternating
A/B pairs against the coherent pre-C1/C3 reconstruction:

| Command | Historical CPU ms | Candidate CPU ms | CPU ratio | Instruction ratio |
| --- | ---: | ---: | ---: | ---: |
| Ring | 830.873 | 3,440.493 | 4.141x | 3.885x |
| gen_server | 2,927.157 | 13,663.577 | 4.668x | 3.589x |

CPU and instruction ranges are disjoint in the more expensive direction. A/A
CPU drift is -0.185% for ring and -0.182% for gen_server. This compares
whole-child CPU with a historical reconstruction, not the original August
executable or startup-subtracted metrics. The other fifteen historical rows
are not refreshed for this product.

### Active classic ACCEPT control

The committed `classic_descriptor_lifecycle:accept_options/0` fixture performs
a classic `prim_inet:async_accept`, verifies inherited options and received data,
and closes the accepted socket, client and listener. An ordinary CLI control
selects the `inet` backend, repeats that fixture and checks complete stdout
against pinned OTP. Each row uses five A/A and five alternating A/B pairs:

| Calls | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| 0 | 634.396 (633.240-639.225) | 631.534 (630.118-632.035) | -0.451% | -0.180% |
| 1 | 650.941 (649.589-653.088) | 650.571 (647.095-656.930) | -0.057% | -0.199% |
| 32 | 837.311 (832.052-839.340) | 832.475 (831.656-837.892) | -0.578% | -0.242% |

Instruction ranges separate in the improving direction. The only separated CPU
ranges occur at zero calls, where A/A drift is +0.609%; the one- and 32-call
CPU ranges overlap. Neither a precise CPU gain nor an active regression is
qualified. Peak RSS ranges overlap. Each child includes OTP bootstrap, eval,
TCP setup, option and data operations, close and cleanup. Subtracting the
zero-call row does not isolate ACCEPT preparation latency.

For replay, use the frozen parent and candidate executables as `BASELINE` and
`CANDIDATE`, the existing fixed comparator and a narrow `FIXTURE_DIR` containing
only the committed `classic_descriptor_lifecycle.beam`. Its measured SHA-256
is `6dfb99d4621c8cbd8977dde6781b6a8afd24b6c28a935142e251928068d97ada`. Keeping
the path narrow avoids shadowing OTP boot modules. For each `N` in 0, 1 and 32:

```sh
oracle_root=$(mise where erlang)
expr="persistent_term:put({kernel,inet_backend},inet), lists:foreach(fun(_) -> ok = classic_descriptor_lifecycle:accept_options() end, lists:seq(1,$N)), io:format(\"accept_iterations=~B~n\",[$N]), halt(0)."
"$oracle_root/bin/erl" +S 1:1 -noshell -pa "$FIXTURE_DIR" -eval "$expr" > "$WORKDIR/accept-$N.expected"
taskset -c "$CONTROL_CPU" python3 scripts/perf-fixed-compare.py \
  --baseline "$BASELINE" --candidate "$CANDIDATE" --cpu "$MEASURE_CPU" \
  --reps 5 --timeout 90 --task-cpu wait4-total --peak-rss \
  --env "DREAM_OTP_ROOT=$oracle_root" --env DREAM_SCHEDULERS=1 \
  --env DREAM_LOG=off --env RUST_LOG=off \
  --expected-stdout "$WORKDIR/accept-$N.expected" \
  --output "$WORKDIR/accept-$N.json" -- erl -noshell -pa "$FIXTURE_DIR" -eval "$expr"
```

### Parked BEAM population

The maintained density harness compares three alternating parent/candidate
campaigns using the committed `spawn_idle.beam` and adjacent pinned-OTP
controls. Each child supplies its own zero-worker baseline and target snapshot;
both runtimes report one online scheduler. All blocks pass process conservation,
readiness, memory, pressure, swap and cleanup guards. The fixture SHA-256 is
`b89e669772195afaff78be06a171c32b23a8da0332f2d56b7d5ccc496a1b6639`.

| Empty parked workers | Parent marginal PSS KiB/worker (range) | Candidate marginal PSS KiB/worker (range) | Median change |
| --- | ---: | ---: | ---: |
| 10,000 | 42.862 (42.830-43.067) | 36.084 (35.900-36.293) | -15.813% |
| 100,000 | 41.811 (41.809-41.818) | 34.881 (34.868-34.883) | -16.574% |

The same three-pair design also covers 10,000 workers retaining payloads.
Each worker performs a full collection and answers a payload hash check before
the population snapshot.

| Retained payload | Parent marginal PSS KiB/worker (range) | Candidate marginal PSS KiB/worker (range) | Median change |
| --- | ---: | ---: | ---: |
| 256 floats | 103.288 (103.252-103.308) | 96.426 (96.388-96.538) | -6.643% |
| 64 mixed tuples | 96.126 (96.109-96.133) | 89.588 (89.382-89.617) | -6.801% |

All reported parent/candidate ranges are disjoint. At 100,000 workers the median difference is 6.930
KiB per worker. Private-memory marginals match PSS in these observations, and
the anonymous component accounts for nearly all of the difference. Matched OTP
marginal PSS is approximately 2.81 KiB per worker at 10,000 and 2.60 KiB at
100,000. At 10,000 workers the matched OTP medians are approximately 13.46
KiB for floats and 21.23 KiB for mixed tuples. These controls are descriptive,
not an original density recovery claim. This qualifies aggregate parked BEAM
population PSS against the compact-construction parent, not native populations,
active ACCEPT, post-peak
shrink or a VM-owned stock decomposition.

For replay, serialize the campaigns and alternate frozen products. The
existing `scripts/perf-process-density.py` accepts `--dream-bin`, `--erl`,
`--counts 10000,100000`, `--payload empty`, `--repetitions 1`,
`--memory-cap-mib 8192` and an external `--output` path. For retained payloads,
use `--counts 10000` and `--payload floats` or `--payload mixed`. Retain the
default guards and match the one-scheduler topology; alternate each product
three times.

The combined source passes the workspace nextest run. Its integrated gate
passed all stages except generated-lock checking; release assemblies refreshed
the stale locks and the focused check passes. A second gate sweep has not run.
Test-composition Task and separately preadmitted cleanup layouts shrink; the
parked population result above is a separate release measurement. The active
ACCEPT control includes the complete child workload. Original recovery,
remaining S3 qualification and final DREAM/erly preflights remain open.
