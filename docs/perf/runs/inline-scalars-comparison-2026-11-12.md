# Inline scalar storage comparison, 2026-11-12

Internal PIDs now use immediate words; finite floats and ordinary local
references use checked raw direct leaves. External identities and magic owners
retain their canonical cold custody. Compact immutable binary descriptors and
boxed uncommon records reduce the compile-time ColdSlot bound from 80 to 48
bytes without narrowing stale-reference generations or accounting quantities.

The measured instruction gains are modest. They do not reach the projected
float cost or establish original pre-C1/C3 recovery. The
[preserved reference](pre-c1-c3-baseline-summary.md) retains that obligation.

## Method and identities

The measured production source is d27b5a2fb. A later checkpoint changes only a
tracer test driver. Both comparisons freeze ordinary default release binaries,
identical workload bytes, symmetric warmups, three A/A pairs and three
interleaved A/B pairs. All runs use the same core and fixed powersave governor.
No competing build, test or measurement runs during capture; an unrelated
persistent BEAM service remains, so this is not host-wide quiescence.

Each run compares complete stdout, including newlines, against live pinned
OTP 29.0.5. Instructions include the common fixed wrapper; marginal differences
cancel setup. Child CPU uses wait4 user plus system time. Instruction A/A
pair deltas stay within 0.0025% for M7 and 0.0060% for the predecessor.
Short CPU samples are noisier and do not support small latency claims.

| Executable | Source | SHA-256 |
| --- | --- | --- |
| M7 | c24b023d6 | 1fa840b53c1a26aa03e9ed284fed7536b172ea83832be203d2c4ad55bdf62bf8 |
| Predecessor | 6bdc33386 | 7f1da80858a9bcd86d5306562b7a68f5a1c76fb8bb50f11e4cf62a4af9f67d56 |
| Candidate | d27b5a2fb | 7877357aa893ad90ef36e74581d7ebbbb8d4570d2cf12a1547bdc6166172cd3c |

## Instruction results

Subtract the smaller complete command from the larger, then divide by its
additional operations. Float inputs are 2000 and 102000; ring uses 1000
processes and 100000/750000 hops; gen_server uses 10000/300000 calls. Separate
pairs explain the tiny difference between the candidate columns below.

| Marginal workload | M7 instructions/op | Candidate instructions/op | Change |
| --- | ---: | ---: | ---: |
| Float | 21979.09 | 19717.05 | -10.292% |
| Ring | 46581.89 | 44774.73 | -3.880% |
| gen_server | 438602.47 | 352642.00 | -19.599% |

| Marginal workload | Predecessor instructions/op | Candidate instructions/op | Change |
| --- | ---: | ---: | ---: |
| Float | 21216.81 | 19718.10 | -7.064% |
| Ring | 45471.05 | 44774.37 | -1.532% |
| gen_server | 374095.40 | 352640.31 | -5.735% |

At 300000 calls, gen_server total instructions fall 19.53% against M7 and
5.69% against the predecessor. Child CPU is 10947.554 -> 8122.732 ms in the M7
pair and 8644.184 -> 8375.304 ms in the predecessor pair. These are CPU
quantities, not measured wall latency. The 1500-3000 Float instructions/op
forecast is not reached, and a 3500-4500 ms gen_server wall result is not
established. Descriptor shrink alone does not prove a threefold reduction in
semantic collection frequency: both Float representations charge two words.

Ordinary candidate .text is 72628881 bytes, versus predecessor 72600017 and
M7 72605393. These are not comparable with historical slim-profile builds.

## Remaining costs and validation limits

The float probe mixes conversion, floating arithmetic, truncation, integer
arithmetic, branching and recursion. Its fitting float cursor path already
exists in the predecessor. A 2M-iteration instruction profile has 40298 samples
and none lost. Observed self-costs include operand Small checks (12.10%),
scoped owner reads (5.19%), lexical operand closure (4.75%), activated literals
(4.29%), equality (4.14%) and run_slot (4.05%). No useful callchains were
recovered. These observations are not a complete causal decomposition or proof
that all remaining work belongs outside the scalar conversion.

A proposed generic trunc return shortcut is not on this measured path. The
interpreter already writes fitting float-to-Small results directly. A
resolved-symbol census of the 102000 probe reaches main once and reaches
neither the generic trunc shim nor the shared float-to-integer helper. No
unmeasured shortcut or attributed speedup is retained.

The production tip passes all gate steps. Workspace nextest reports 11103
passes and one tracer-driver slot-budget failure; its exact isolated rerun
passes unchanged. The driver has a concrete missing wait class for asynchronous
autoload. Its correction preserves 400 slots and every result/error assertion,
and all three tracer cases pass twenty repetitions. The broad failure's exact
dynamic module was not captured. No wholly green broad run is claimed.

## Replay

Use the retained probe input named blindspot_probe.beam, SHA-256
180e70fb638dff48dd2bbd0edc0908476099585cc3f2fa7a9c4fac1abdbf0a6b.
Its float clause computes float(N) * 1.25 + 0.5 and adds trunc(F) band 3 before
tail recursion. The committed ring.beam hash is
5c3f840cc004c25d22c144096e336f5b0dc293e651e982bf16cbee7239401c60;
ping_pong_bench.beam is
21cfc2f3fcd02f77805023f2715eb3c52b781e7c6a7afe162819b3dd9a9fb055.

Set REFERENCE/CANDIDATE to frozen executables, PROBES to the retained input
directory, FIX to crates/dreamvm-test-fixtures/fixtures, SCRATCH outside the
checkout, CORE to the same verified core and OTP to the pinned installation.
For each input, generate full expected stdout with erl +S 1:1 +A 1 -noshell,
using -pz for fixture directories, then invoke scripts/perf-fixed-compare.py
with --reps 3 --task-cpu wait4-total --expected-stdout and an external --output.
Use these identical executable arguments in both arms:

```text
run $PROBES/blindspot_probe.beam blindspot_probe:run/3 gc_cold float 2000 --pa $PROBES
run $PROBES/blindspot_probe.beam blindspot_probe:run/3 gc_cold float 102000 --pa $PROBES
run $FIX/ring.beam ring:run/2 1000 100000 --pa $FIX
run $FIX/ring.beam ring:run/2 1000 750000 --pa $FIX
run $FIX/ping_pong_bench.beam ping_pong_bench:run/1 10000 --pa $FIX --pa $FIX/otp
run $FIX/ping_pong_bench.beam ping_pong_bench:run/1 300000 --pa $FIX --pa $FIX/otp
```

The pinned oracle prints each run's returned value after the workload's own
output, matching ordinary run-mode stdout. Keep raw samples outside the repo.
