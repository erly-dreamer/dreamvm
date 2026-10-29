# Scoped native transaction, 2026-10-28

The canonical-state ABI 3.6 experiment is rejected and removed. The default-off
ABI 3.5 candidate remains unpromoted. After the reference-guard
and spawned-child generation corrections, a matched-source ordinary-release
comparison costs 38.463% more CPU for ring and 59.001% more for gen_server.
Useful native coverage does not establish a faster runtime.

## Canonical-state run rejection, 2026-10-29

The canonical-state run fails its ordinary-default selection fence. It keeps
canonical registers and frames, uses narrow typed helpers and actual linked
machine calls, and avoids host-stack growth on cross-function tails. Those
structural changes still cost more CPU and instructions on both original
workloads. Remove the experiment rather than extend its helper protocol.
Investigate remaining shared ordinary execution costs next.

Both releases use source `9220a2e5386dec328d7e84e1c46daedd6862dae1`, Rust
1.95.0, erly `28b5acf58fdad2925a9443cb035a42e8a4ac2ecb`, pinned OTP 29.0.5
and the same frozen original fixtures. The ordinary CLI SHA-256 is
`e419cc363b8091dd04fc570c980fba0c8c6adeabc8424f4ed58334aea2bd932b`;
the candidate SHA-256 is
`0507ddc8b87f27a8303482d8bffa5b1e946a7c2715f8554796a4232540b6d8ed`.
Only the candidate enables the direct backend `canonical-run-jit` feature.
Neither enables test observation or diagnostic compiler flags.

Five A/A and five interleaved A/B pairs per workload use the fixed-work method
below, the same pinned CPU and fixed governor, complete expected OTP stdout
and exit checks, whole-child CPU, and hardware-counter scheduling checks.
Central values are medians; ranges are observed minima and maxima, not
confidence intervals.

| Workload | Ordinary CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| Ring, 1000 processes and 750K hops | 3,316.808 (3,288.426-3,363.682) | 4,436.762 (4,357.306-4,471.249) | +33.766% | +24.156% |
| Gen_server, 300K requests | 13,705.971 (13,590.633-14,039.506) | 20,134.667 (19,654.394-20,624.750) | +46.904% | +28.079% |

CPU and instruction ranges separate in both rows. Every paired CPU result is
slower: ring by 30.047% to 34.921%, and gen_server by 43.400% to 51.757%.
A/A CPU medians differ by +0.530% and +2.072%, with overlapping ranges.
Sibling activity stays below 0.875% throughout; the losses exceed the observed
control noise. These samples establish the rejection without further tuning.
Ring command peak RSS rises 3.288% with separated ranges; gen_server RSS ranges
overlap. Command peaks do not establish density or explain its cause.

The discarded source passes the coherent producer and runtime controls for
original request/ring results, non-GC semantic debit agreement with independent
ordinary execution, an actual synchronous linked child, and a sole caller-Y
Young value across a real Minor and slot end. Fixture provenance, transient
build-budget rejection, affected strict lint and both independent source
reviews pass. A narrow Dispatcher loan/unwind test passes Miri; it does not
qualify the whole FFI bridge. Partial native work is observed in the actual
client, server, callback and reply. WaitTimeout retains ordinary execution.
Broader observer, lifecycle, resource, fairness and integer-priority acceptance
is not claimed. Correctness controls do not establish a performance benefit.

The implementation, feature, ABI/product definitions, helper graph and private
fixture are removed. Git retains the experiment source; there is no dormant
provider or preservation branch. The preceding runtime remains selected.
The result does not establish recovery against the original pre-C1/C3 metrics.

To reproduce, use the recorded experiment source. Build ordinary release and
freeze it, then build with the direct candidate feature and freeze that
executable separately. Set `BUILD_TARGET` to the isolated Cargo target and
`BASELINE` and `CANDIDATE` to external frozen binary paths:

```sh
cargo build --release --locked -p dreamvm-cli
cp "$BUILD_TARGET/release/dreamvm" "$BASELINE"
cargo build --release --locked -p dreamvm-cli \
  --features dreamvm-jit-cranelift/canonical-run-jit
cp "$BUILD_TARGET/release/dreamvm" "$CANDIDATE"
```

Use the original ring and request replay commands below with those frozen
binaries. Keep raw captures outside the repository.

## Matched-source coverage comparison, 2026-10-29

Both executables use source `80cfbf1323083cd4659bc9785c464f2416047bdd`, Rust
1.95.0, erly `28b5acf58fdad2925a9443cb035a42e8a4ac2ecb`, pinned OTP 29.0.5
and identical frozen fixtures. The ordinary default CLI SHA-256 is
`dcb11cb98f636199c2a5e06082de44f3b930f551326400929b5fd3cebb53b359`.
The transaction-enabled CLI SHA-256 is
`006fa5c0b11d0144ba1dd737af1720ef7262d875f284d602a19143a11e17423a`.
It adds only the direct backend feature documented below. Neither build uses
test observation or diagnostic compiler flags. The projection experiment is
not part of either executable.

Each original workload uses five A/A and five alternating A/B pairs, with
the same controls and whole-child CPU metric described below. Complete OTP
stdout and exit status agree: ring returns 750 and gen_server returns 300000.
The comparison prices the native configuration, including startup and JIT
preparation, rather than isolated generated-body cost. Central values are
medians, changes are ratios of medians, and ranges are observed minima and
maxima rather than confidence intervals.

| Workload | Default CPU ms (range) | Native CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| Ring, 1000 processes and 750K hops | 3,359.444 (3,334.235-3,385.839) | 4,651.587 (4,635.487-4,705.862) | +38.463% | +57.069% |
| Gen_server, 300K requests | 13,503.326 (13,473.597-13,575.494) | 21,470.381 (21,050.512-21,700.035) | +59.001% | +66.023% |

Every paired CPU observation is slower: ring by 37.039% to 40.220%, and
gen_server by 55.063% to 60.582%. CPU and instruction ranges separate in both
rows. A/A CPU changes are +1.057% and -0.295%, respectively, with overlapping
ranges. Sibling activity remains below 0.875% for ring and 0.292% for
gen_server; the losses are much larger than the observed control noise.
Counter scheduling checks pass. Ring command peak RSS rises by 2.371% with
separated ranges; gen_server ranges overlap. Neither result isolates heap
cost or establishes population density.

These rows share one source and two binaries; they are not combined with
earlier candidates' best rows. They qualify neither an ordinary-default gain
nor original pre-C1/C3 recovery. The separately measured adjacent projection
experiment below is rejected.

## Adjacent projection experiment

The shared adjacent tuple projection is rejected and removed. Its ordinary ring
CPU improvement does not justify the added complexity alongside a separated
native gen_server regression. Do not continue with smaller projection
experiments. The subsequent
[canonical-state run](#canonical-state-run-rejection-2026-10-29) is also
rejected after completing its matched ordinary-default comparison. A profile of the
matched parent identifies entry, binding, shape and frontier costs; the profile
is diagnostic, not release timing.

The candidate source is `ba6161e37d`, with direct default-off
`dreamvm-interp/adjacent-tuple-projection`; the native build also enables
`dreamvm-jit-cranelift/scoped-transaction-jit`. The matched parent and its
ordinary and native binary identities are in the preceding comparison. The
candidate ordinary CLI SHA-256 is
`e80ac42080d3b4d1006119afe1c8db74a86ffd398d1ac4a16b7e13723c23e4d0`;
the native CLI SHA-256 is
`daf2af2458dd3d45fc8bebc453c1ae47a7d7df9a4e98f6002e086ed70e65a52e`.
Both retain the preceding toolchain, fixtures and build controls. The merged
experiment was reverted; the resulting runtime tree matches the parent product.

Each row uses five A/A and five alternating A/B pairs with complete OTP output
and exit agreement, the same whole-child CPU and instruction measures, and
observed minimum and maximum ranges. The A/A CPU ranges overlap in every row.

| Configuration and workload | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| Ordinary ring | 3,325.528 (3,314.041-3,364.105) | 3,246.975 (3,222.832-3,289.308) | -2.362% | +0.472% |
| Ordinary gen_server | 14,028.625 (13,847.650-14,124.954) | 13,736.216 (13,352.161-13,979.997) | -2.084% | -0.353% |
| Native ring | 4,665.657 (4,647.498-4,767.542) | 4,774.771 (4,735.118-4,899.403) | +2.339% | +1.246% |
| Native gen_server | 21,356.519 (21,269.974-21,492.721) | 21,874.889 (21,759.504-21,945.912) | +2.427% | +0.273% |

Ordinary ring and native gen_server CPU ranges separate; all five native
gen_server pairs are slower. The other CPU ranges overlap, so their median
changes do not qualify a gain or loss. Instruction ranges separate in every
row. Candidate command peak RSS ranges are higher and separated in all four
rows; command peaks do not establish per-process density or its cause. These
results do not establish historical recovery.

## Earlier gen_server experiments

Moving immutable qualification to the existing artifact owner and reusing
already qualified source ordinals lowers the initial observed cost substantially.
The follow-up still increases CPU by 52.048% and instructions by 59.703%.
A subsequent compact primitive boundary does not improve the observed cost.

The ordinary default baseline source is
`0ae37ea85cadb11c6c460643d361daa225594224`, CLI SHA-256
`2b950daaa99dcefe57864b2c454152f49424dc1d6d5e868ba0e5e49e3a3bf713`.
The initial candidate source is `eb8afa0f0d0e17b31e350bb78fcc263faa5a7e04`, CLI
SHA-256 `4a4cb35376140182044ade48e06a1a4ea9d797367f1fd80c79c7c7331c649708`.
The candidate with entry qualification at publication is
`9d4ecb52881859e5f08702f90ac4188bcb0d51e1`, CLI SHA-256
`7f9a38b9edae46e762011d7fdcf075754402b80cb44b5233fbfe3f84dd833ace`.
The compact primitive candidate source is
`1f980f6245db9a5fcffc626bff3911d75cd640b8`, CLI SHA-256
`9fcdd090767b5f2b8962e901a38a57f0b6412e834e20958007e2f51be9a5c7b5`.
These use Rust 1.95, erly `28b5acf58fdad2925a9443cb035a42e8a4ac2ecb`, pinned
OTP 29.0.5 and the same frozen fixtures. The candidate adds only the direct
backend feature `dreamvm-jit-cranelift/scoped-transaction-jit` to the default
CLI release configuration. Neither executable enables test observation or
diagnostic compiler flags.

Five A/A and five alternating A/B pairs check complete expected OTP stdout
and exit status. Both legs use the same pinned CPU, fixed powersave governor,
common wrapper and hardware-counter coverage checks. CPU is whole-child
user plus system time; instructions include the common wrapper. Observed
ranges are minima and maxima, not confidence intervals.

Each row measures gen_server with 300K requests in a separate campaign
against the same immutable baseline.

| Candidate | Baseline CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| Initial | 14,044.034 (13,947.571-14,076.729) | 48,362.187 (48,032.076-48,792.297) | +244.361% | +345.099% |
| Entry qualified at publication and ordinal reuse | 13,931.469 (13,671.980-14,144.760) | 21,182.559 (21,023.127-21,365.666) | +52.048% | +59.703% |
| Compact bound primitive and complete panic boundary | 13,605.602 (13,480.267-14,050.233) | 21,213.114 (20,895.480-21,513.088) | +55.915% | +62.154% |

Every initial paired CPU observation is slower by 241.994% to 246.617%. A/A median
CPU change is +0.417%, with overlapping ranges. The measured core is active
for over 99% of each sample; its otherwise idle sibling is active for
0.102% to 0.419%. The loss is much larger than the observed noise. Command
peak RSS ranges overlap and establish no density improvement.

Every follow-up pair is slower by 51.050% to 54.306%, with separated CPU
ranges. Its A/A CPU median change is +2.289%, with overlapping ranges;
instruction work is effectively unchanged in that control. The measured core
is active for over 99% of each sample and its sibling for 0.047% to 0.431%.
The loss is much larger than the observed control noise. Candidate command
peak RSS rises by 2.910% with separated ranges; this does not isolate heap
storage or establish a population-density change.

The compact boundary's CPU ranges overlap the preceding candidate's ranges;
no CPU benefit is established. All five pairs remain slower than their
ordinary baseline, by 48.720% to 59.589%. A/A CPU changes by -2.108% with
overlapping ranges, and sibling activity stays below 0.496%. Its instruction
work is higher than the preceding candidate's, with separated ranges.
Command peak RSS rises by 3.108% against its matched baseline with separated
ranges, without identifying a heap or density cause. Further wrapper tuning
is paused; the next investigation attributes actual semantic helper work and
read/projection intervals through the original consumers.

The compact-carrier protocol is rejected. Retain its independent correctness
work: complete helper panic containment, committed-successor handoff, and
the stronger return, fused and retirement controls. An untimed census of the
measured source finds repeated tuple projection and guard work, no generated
Jump steps in the observed request plans, and only setup transaction work in
the original ring workload.

The subsequent unpromoted implementation restores the original operation
interface and closes two real coverage gaps. The reference guard in
`gen:reply/2` completes through its canonical primitive. Selected MFA child
birth retains the existing exact published callable generation, following
direct-spawn admission; Activated-only ownership had prevented the hot ring
loop from reaching native nomination. The original ring returns 750 and
publishes generated arithmetic in `ring:loop/3`. Focused transaction and
spawn lifecycle controls pass. Those controls establish behavioral coverage;
the matched-source table above supplies the subsequent release timings.
Neither establishes complete performance acceptance.

The initial candidate's separate ordinary-release cycle profile completes the
same workload and output with 4,759 samples and no lost samples. Flat self
sample shares include
20.64% in SHA-256 block processing, 13.65% in transaction cost fingerprinting,
4.46% in source-entry lookup and 1.47% in canonical artifact-key decoding.
These are sampled cycle-event observations, not instruction or CPU-time shares.

Source inspection finds key decoding, source-cost and layout fingerprinting,
and definition lookup in repeated readiness and entry qualification. The
follow-up moves these immutable checks to the existing artifact publication
boundary and reuses the entry predicate for an already qualified source
ordinal. The original emitted-object proof and per-entry generation,
observer, frame, budget and source checks remain. The descriptor digest is
already stored; this is not repeated hashing of native text. The table measures
the combined change; profile shares do not predict individual gains.

A follow-up profile of the corrected candidate completes the same output
with 4,183 samples and no lost samples. Its largest flat self shares include
5.81% in a libc copy routine, 3.09% in transaction source-shape checks, 2.92%
in ArcSwap loading, 2.44% in ordinal lookup and 2.06% in transaction entry.
Repeated fingerprinting no longer dominates. These observations do not yet
attribute the remaining whole-call loss to specific transfers or helpers;
the ordinary default build of the same source is the control below.

## Ordinary default control

The default release source is `1dc3b0bb628fa807381ed6517ce36baa21ee2138`,
SHA-256 `7ed6419cae8829e012cd25a5f4d111031e965a8afcaad972bcd7d47edaf73bf3`.
Its Rust source matches the corrected candidate; intervening commits change
documentation only. The direct transaction feature is disabled.

Three A/A and three alternating A/B pairs compare this default executable
with the original ordinary baseline. CPU medians are 14,115.210 ms
(14,076.753-14,130.740) and 13,697.544 ms (13,541.704-13,870.153), a -2.959%
change with separated observed ranges and all three pairs improving.
Instructions rise by 1.114%. A/A CPU changes by -0.696%, with overlapping
ranges; sibling activity stays below 0.564%.

This diagnostic does not reproduce the transaction-enabled product's large
regression in the ordinary default build. It does not isolate the costs of
feature-enabled interpreter checks from actual native execution, or establish
a new default performance gain across the basket. Peak RSS rises by 5.966%
with separated ranges; that does not identify heap storage or population
density. The compact-boundary comparison above retains the existing effect
owners but establishes no CPU improvement.

## Qualification

The published coverage correction passes focused transaction and spawn
controls, strict workspace and transaction-enabled lint, formatting and
documentation checks. The integrated gate's remaining stages pass, including
SDK consumers and native benchmark smoke; its default-feature recipe lint
failure is corrected and the affected lint rerun passes. This candidate has
not repeated workspace nextest or the final preflights.

The corrected source passes the source-plan suite, focused transaction
controls and affected strict lint. Controls include the real request, exact
receive-wake and selected-send successors, queued and rooted major GC,
timeout expiry, trace/reload interruption, postlease panic/resource retirement,
instruction-step cap and old-product refusal fallback. Broader affected checks,
resource and lifecycle qualification, and final DREAM/erly preflights remain
open. This comparison does not refresh the other original workloads or
establish pre-C1/C3 recovery. Ready transaction heads can supersede the bounded
integer product; successful overlap on the original integer, mutual, tail
and binary workloads also needs qualification before promotion.

The compact source additionally checks completed conditional CatchEnd under
the real gen_server:call/2 return certificate, qualification of a distinct
fused frontier, post-effect refusal without replay and a post-settlement panic
with its original pending outcome retained. These strengthen correctness
evidence; they do not qualify native performance.

## Replay

Build the candidate with the direct backend feature:

Check out the recorded experimental source before building; this feature is
not a selection in the ordinary baseline build.

```sh
cargo build --release --locked -p dreamvm-cli \
  --features dreamvm-jit-cranelift/scoped-transaction-jit
```

Freeze both executables and the original fixtures outside the repository.
Set the path and CPU variables as in the
[fixed-work method](runtime-cost-refresh-2026-10-27.md#measurement), with
`EXPECTED` containing the pinned OTP output `300000` followed by a newline.

```sh
taskset -c "$CONTROL_CPU" python3 scripts/perf-fixed-compare.py \
  --baseline "$BASELINE" --candidate "$CANDIDATE" --cpu "$MEASURE_CPU" \
  --reps 5 --timeout 90 --task-cpu wait4-total --peak-rss \
  --expected-stdout "$EXPECTED" --output "$WORKDIR/gen-server.json" -- \
  run "$FIXTURE_DIR/ping_pong_bench.beam" ping_pong_bench:run/1 300000 \
  --pa "$FIXTURE_DIR" --pa "$FIXTURE_DIR/otp"
```

For the original ring row, set `RING_EXPECTED` to a file containing `750`
followed by a newline:

```sh
taskset -c "$CONTROL_CPU" python3 scripts/perf-fixed-compare.py \
  --baseline "$BASELINE" --candidate "$CANDIDATE" --cpu "$MEASURE_CPU" \
  --reps 5 --timeout 90 --task-cpu wait4-total --peak-rss \
  --expected-stdout "$RING_EXPECTED" --output "$WORKDIR/ring.json" -- \
  run "$FIXTURE_DIR/ring.beam" ring:run/2 1000 750000 --pa "$FIXTURE_DIR"
```

Serialize builds, tests and profiles separately from comparative timing. Raw
captures and profiles belong outside the repository while useful.
