# Scoped native transaction, 2026-10-28

The default-off ABI 3.5 candidate executes the real client, server loop and
callback, but remains more expensive on the original gen_server workload.
Moving immutable qualification to the existing artifact owner and reusing
already qualified source ordinals lowers the observed cost substantially.
The follow-up still increases CPU by 52.048% and instructions by 59.703%.
A subsequent compact primitive boundary does not improve the observed cost;
the candidate is not selected for ordinary runtime use.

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
Both use Rust 1.95, erly `28b5acf58fdad2925a9443cb035a42e8a4ac2ecb`, pinned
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
spawn lifecycle controls pass. These are behavioral observations, not new
release timings or a complete performance acceptance claim.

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

Serialize builds, tests and profiles separately from comparative timing. Raw
captures and profiles belong outside the repository while useful.
