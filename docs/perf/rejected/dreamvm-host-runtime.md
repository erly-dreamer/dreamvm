# Rejected dreamvm-host-runtime performance candidates

## Borrow the live node name during raw `Context::send` classification

**Idea:** The candidate added the direct default-off
`raw-send-scoped-node-name` feature and a doc-hidden
`VmIdentityDomain::with_node_name` helper. With the feature enabled,
`Context::send` borrowed the current node name for the synchronous
`send_destination` projection instead of borrowing a temporary owned
`HostOpSender::live_node()` snapshot. The change introduced a cross-crate
borrow helper and a feature-gated path around a single classification step.

**Verdict:** Reject this implementation as not worth the added helper and
feature-guard complexity. It produced a localized CPU benefit for rejecting a
malformed 4096-attempt tuple row and a small peak-RSS reduction for the
one-attempt tuple row. The accepted-destination serial rows showed no
established CPU benefit, and the two threaded rows had wide intervals and
material block-to-block variation. The evidence does not establish losses on
every row or equality between the implementations.

**Evidence and workload (2026-10-19):** The maintained
`dreamvm` `raw_context_send` harness-free benchmark measured the direct
`Context::send` consumer under ordinary release defaults. A used the ordinary
path with the candidate feature off; B added only
`dreamvm-host-runtime/raw-send-scoped-node-name`. Both builds used the same
clean DREAM and Erly source states, lockfile, toolchain, and release settings.
The full Cargo artifact graphs each contained 549 records and matched after
erasing only this feature. A was built with
`cargo build --release --locked -p dreamvm --bench raw_context_send
--message-format=json-render-diagnostics`; B used the same command with
`--features dreamvm-host-runtime/raw-send-scoped-node-name`.

The frozen release peers were 82,463,128 bytes for A (SHA-256
`700b9e3f069b80945b730505dc7773288e08c0a6295f86854b65cfd6b09089ff`) and
82,462,288 bytes for B (SHA-256
`62c48e3a65e58965ad2799e0a283ad106eed4589b7491f2bc2dabb7470c8f036`). The
source, lockfile, build, functional, graph, and binary bindings remain in the
external comparison packet at
`/home/dhedlund/audrey/dreamvm/orchestration/messaging-f0035-raw-context-send-2026-10-19/release-comparison/`.

The ten fixed rows were `pid-1`, `pid-4096`, `atom-1`, `atom-4096`,
`tuple-1`, `tuple-4096`, `invalid-tuple-1`, `invalid-tuple-4096`,
`pid-threaded-4096`, and `tuple-threaded-4096`. Each executable invocation
used the row selected through `DREAM_RAW_CONTEXT_SEND_ROW` and checked exit
status, empty stderr, exact two-line output, accepted/rejected/received counts,
ordering, normal-reply completion, and drained shutdown. The threaded rows ran
two independent registered services in one VM, each sending 4096 messages;
their callback threads were checked as distinct, without asserting that every
send overlapped. The consumer covers local destinations and malformed-tuple
rejection; it does not measure remote distribution.

For each ordinary row the initial block used seven AA and seven AB pairs. Each
threaded row also used a follow-up block of seven AA and seven AB pairs, pooled
after its initial block. In total the campaign retained 360 raw records: 24
warm and 336 measured invocations, with 84 AA and 84 AB pairs and no
exclusions. The workload ran on CPU 2 for serial rows and CPUs 2 and 3 for
threaded rows; the CPU 6 observer sampled every 250 ms. Across the campaign it
recorded 586 host samples, a maximum sample gap of 0.259 s, maximum per-workcore
quiet-gate busy fraction of 2.93%, zero observed builders, and zero workload CPU-steal
ticks. The host was an Intel Core Ultra 9 285HX; Cargo/rustc were 1.95.0 and
perf was 7.2.2.

Reproduce a phase with
`python3 /home/dhedlund/audrey/dreamvm/orchestration/messaging-f0035-raw-context-send-2026-10-19/release-comparison/run-row.py ROW RUN_ID`.
Each phase uses two warm invocations followed by seven interleaved AA and
seven AB pairs, the fixed quiet-host gate, and the bounded process-group
supervisor. The comparator uses `--peak-rss --task-cpu wait4-total`. For each
metric and phase, the paired effect is the median of the individual
`100 * (B/A - 1)` effects. Its 95% interval bootstraps the paired median with
10,000 `Random(20261018).choices` resamples, resetting the RNG for each metric
and phase; sorted values 249 and 9749 are the endpoints. For threaded rows,
the pooled order is `initial` followed by `followup7`. Instruction and cycle
counts include the measured shim, C supervisor, and executable, excluding the
outer comparator. Wait4 child CPU is the direct executable child's user plus
system CPU time; peak RSS is that child's whole-command peak, not an allocation
or retained-heap measurement.

AB compares the candidate B with baseline A. Negative effects mean B used less
of that metric. Instructions and cycles are in millions (M); child CPU is in
milliseconds; RSS is in KiB. The table reports A and B medians followed by the
median paired effect and 95% interval.

| Row (paired N) | Instructions (M) | Cycles (M) | Child CPU (ms) | Peak RSS (KiB) |
| --- | --- | --- | --- | --- |
| `pid-4096` (7) | 5,524.734→5,515.260; −0.060% [−1.231,+0.278] | 2,285.794→2,281.316; −0.359% [−0.901,+0.300] | 448.466→442.775; −0.728% [−1.493,+0.035] | 59,704→59,720; +0.871% [−1.493,+1.497] |
| `atom-4096` (7) | 5,518.870→5,522.375; −0.061% [−0.368,+0.239] | 2,286.483→2,288.990; +0.027% [−0.249,+0.489] | 450.177→447.212; −0.298% [−0.632,+0.328] | 59,580→59,572; −0.227% [−1.000,+0.364] |
| `tuple-4096` (7) | 5,508.033→5,538.502; +0.553% [−0.360,+1.357] | 2,275.022→2,294.099; +0.632% [−0.190,+0.914] | 447.310→448.127; +0.139% [−0.370,+0.242] | 58,992→59,472; +0.462% [−0.328,+1.614] |
| `invalid-tuple-4096` (7) | 131.905→131.859; −0.007% [−0.122,+0.000] | 81.456→80.968; −0.553% [−1.076,+0.314] | 7.203→7.033; −3.140% [−3.702,−0.577] | 48,096→48,304; +0.742% [−0.732,+1.712] |
| `pid-threaded-4096` (14) | 7,180.606→6,830.298; −2.631% [−23.029,+10.435] | 3,202.937→3,070.285; −1.948% [−18.357,+8.045] | 652.621→626.792; −1.225% [−17.674,+8.825] | 70,210→69,826; +0.076% [−0.680,+0.679] |
| `tuple-threaded-4096` (14) | 9,172.562→9,077.903; −3.558% [−13.939,+14.541] | 3,896.810→3,856.770; −2.773% [−11.260,+11.665] | 789.322→780.629; −2.227% [−10.853,+11.242] | 69,644→69,632; −0.035% [−1.057,+1.182] |
| `pid-1` (7) | 121.654→121.564; +0.004% [−0.086,+0.012] | 78.516→78.400; −0.344% [−0.591,+0.475] | 6.470→6.641; +1.542% [−0.574,+4.360] | 48,216→48,500; +0.615% [−0.649,+0.905] |
| `atom-1` (7) | 121.719→121.823; +0.086% [−0.029,+0.115] | 78.302→78.517; +0.437% [−0.458,+0.570] | 6.587→6.547; −0.992% [−2.490,+1.282] | 49,196→48,756; −0.543% [−1.081,+0.880] |
| `tuple-1` (7) | 121.700→121.620; −0.011% [−0.104,+0.082] | 78.715→78.477; −0.820% [−1.658,+0.416] | 6.484→6.470; +0.999% [−3.778,+2.653] | 48,936→48,328; −0.818% [−1.390,−0.065] |
| `invalid-tuple-1` (7) | 121.315→121.290; −0.021% [−0.079,+0.133] | 78.126→78.005; −0.143% [−0.684,+0.403] | 6.480→6.529; −0.244% [−1.270,+1.825] | 48,436→48,064; +0.150% [−1.079,+0.363] |

AA uses the baseline executable in both arms and records control variation; it
is reported separately and is not subtracted from AB.

| Row (paired N) | Instructions (M) | Cycles (M) | Child CPU (ms) | Peak RSS (KiB) |
| --- | --- | --- | --- | --- |
| `pid-4096` (7) | 5,513.672→5,531.508; −0.002% [−0.194,+0.356] | 2,281.951→2,285.479; −0.006% [−0.200,+0.238] | 443.170→444.536; +0.288% [−0.453,+0.629] | 59,612→59,088; −0.108% [−0.772,+0.102] |
| `atom-4096` (7) | 5,532.940→5,540.336; +0.134% [−1.760,+0.941] | 2,286.940→2,290.349; +0.121% [−1.399,+0.970] | 447.972→450.495; +0.563% [−1.281,+1.940] | 59,020→59,000; −0.068% [−1.197,+0.962] |
| `tuple-4096` (7) | 5,553.332→5,547.314; +0.425% [−1.227,+1.114] | 2,294.532→2,291.621; +0.466% [−0.969,+0.803] | 452.163→450.198; −0.428% [−0.765,−0.107] | 59,776→59,888; −0.067% [−0.661,+2.000] |
| `invalid-tuple-4096` (7) | 131.952→132.007; +0.051% [−0.023,+0.095] | 81.579→81.375; −0.334% [−0.614,+0.617] | 7.169→7.246; +0.057% [−2.352,+0.791] | 48,256→48,448; −0.074% [−1.983,+1.467] |
| `pid-threaded-4096` (14) | 7,019.183→7,696.390; +11.139% [−0.010,+26.107] | 3,135.854→3,375.607; +9.167% [+0.326,+19.828] | 642.066→684.304; +8.929% [−1.080,+18.949] | 70,322→69,726; −0.725% [−1.808,+0.904] |
| `tuple-threaded-4096` (14) | 9,465.875→8,123.003; +3.111% [−14.482,+13.901] | 3,990.825→3,526.919; +2.492% [−12.495,+11.213] | 805.793→713.997; +2.566% [−13.505,+10.681] | 69,886→69,490; −0.609% [−1.458,+1.005] |
| `pid-1` (7) | 121.769→121.676; −0.024% [−0.076,+0.019] | 78.778→78.241; −0.118% [−1.179,+0.536] | 6.521→6.455; −1.689% [−3.072,+1.136] | 48,656→48,588; −0.620% [−1.337,+0.330] |
| `atom-1` (7) | 121.627→121.819; +0.002% [−0.075,+0.202] | 78.000→78.205; +0.263% [−0.381,+1.270] | 6.455→6.487; −0.092% [−2.419,+2.465] | 48,492→48,564; −0.173% [−0.256,+0.417] |
| `tuple-1` (7) | 121.619→121.743; +0.102% [−0.031,+0.268] | 78.260→78.146; −0.590% [−0.849,+0.355] | 6.410→6.517; +0.702% [−2.575,+2.083] | 48,536→48,416; +0.198% [−0.836,+0.653] |
| `invalid-tuple-1` (7) | 121.276→121.336; +0.057% [−0.089,+0.136] | 77.936→78.192; +0.497% [−0.710,+0.605] | 6.517→6.453; +2.218% [−4.631,+4.932] | 48,428→48,068; −0.226% [−1.660,+0.132] |

The two threaded AB blocks are also shown separately to make their variation
visible; the pooled row above contains all 14 pairs for each metric.

| Row / block | N | Instructions (M) | Cycles (M) | Child CPU (ms) | Peak RSS (KiB) |
| --- | ---: | --- | --- | --- | --- |
| `pid-threaded-4096` / `initial` | 7 | 6,555.129→6,441.068; −1.740% [−19.386,+25.937] | 2,962.206→2,926.677; −1.199% [−15.115,+19.463] | 605.688→605.019; −0.110% [−14.416,+18.908] | 70,488→69,344; −0.136% [−3.104,+0.679] |
| `pid-threaded-4096` / `followup7` | 7 | 7,269.370→7,891.645; −4.126% [−31.445,+10.435] | 3,220.841→3,452.757; −3.210% [−25.220,+8.045] | 656.006→706.376; −3.013% [−24.195,+8.825] | 70,040→70,144; +0.239% [−0.437,+0.928] |
| `tuple-threaded-4096` / `initial` | 7 | 9,130.591→9,428.344; +12.306% [−25.499,+23.133] | 3,885.539→3,989.353; +10.171% [−20.300,+18.705] | 789.015→794.915; +9.719% [−19.392,+16.192] | 69,744→69,664; −0.759% [−1.057,+1.182] |
| `tuple-threaded-4096` / `followup7` | 7 | 9,442.039→9,035.660; −3.708% [−12.076,+4.054] | 3,979.706→3,845.858; −2.815% [−9.808,+3.408] | 808.536→775.305; −2.793% [−9.242,+4.298] | 69,276→69,560; +0.770% [−2.451,+1.766] |

**Source disposition:** The feature, scoped-name helper, feature-only
`Context::send` path, and borrowed-helper lifetime test have been removed. The
ordinary production and term sources are restored to their baseline form; the
node-identity classification regression test remains and exercises the
ordinary path. The common `raw_context_send` benchmark, its dependencies, and
its ten workloads remain as the maintained consumer. The underlying
performance finding remains open; this rejection applies to this scoped-borrow
implementation.

**Reopen when:** A simpler implementation demonstrates a repeatable CPU or
resource benefit on the maintained consumer without adding equivalent
cross-crate borrowing and feature-guard complexity, while preserving
identity-publication and error behavior.
