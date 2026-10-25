# Bound native child bodies, 2026-10-25

The selected integer child calls its verified private body through the existing
bound artifact and reader loan. Removing its repeated public entry wrapper
uses 24.3% less CPU and 31.0% fewer instructions on the original external-call
workload. Append and ring controls are near flat. A small gen_server CPU
regression repeats in a larger campaign and remains an attribution task.
The external-call row still costs 2.42x the pre-C1/C3 reconstruction's CPU.

## Frozen products and inputs

| Product | DREAM source | Executable SHA-256 |
| --- | --- | --- |
| Published request-storage parent | `2e1a01f6f4c8c829dbad7333cf1b402245ff9cd9` | `53d928bcfbe9f6292bfacab8943477fbcf1f8f7f778ce91b98a4c7d801e0f9a9` |
| Selected child body | `f36b28382325c1d20e4ece65d68608051a5d8749` | `4e08d1cfa4465f06cfd758161a2f90043d213a5cf6cb1fa7166b3dfb83f65ec3` |

Both use erly `28b5acf58fdad2925a9443cb035a42e8a4ac2ecb`, Rust 1.95.0,
embedded OTP 29.0.5 and Elixir 1.20.3-otp-29, ordinary default CLI features,
and `cargo build --release -p dreamvm-cli`. No profiling, test-observation or
compiler/profile override is enabled. Public ABI 2.1 remains unchanged;
lowering schema 8 and the changed provider fingerprint bind the private call.

The historical binary is the coherent source/build-class reconstruction in the
[complete CPU refresh](runtime-cost-refresh-2026-10-24.md): DREAM
`1461a5bf5709fbff8ef985ed188cf004e5c6d568`, erly
`9fdd1a60d8cc555a267cdb044780d63b4ceef442`, Rust 1.94.0, embedded OTP
29.0.1 and Elixir 1.20.2-otp-29, with its original default unsafe features.
Its executable SHA-256 is
`7a75797b69d6d52795ce846179f2a960f2f173e6b7fe42ee7e9f2ad7dc0cd97f`.
It is not the original August executable or an isolated C1/C3 counterfactual.

All legs use the same frozen original fixtures as the complete refresh.
The external caller and callee SHA-256 values are respectively
`e5e347198afca8c42588bc5142224a42eea7082168c190414631d8fd14bc4505` and
`d8d191d13e3e7c669f682bc9da331f7a7653dda0dcad9a7866355a11f495c85f`.
The original two-export append fixture remains
`b58b464958df29151758a0b83cdab7d85346e6ea07053d6bf91c8af70439ed04`.
Pinned OTP 29.0.5 supplies complete expected stdout; every measured invocation
matches those bytes and exits successfully.

## Method and results

Use `scripts/perf-fixed-compare.py` with frozen executables, `--task-cpu
wait4-total`, `--peak-rss`, `--expected-stdout`, `--reps 7` and `--timeout 90`.
Each row has symmetric warmups, seven A/A pairs and seven alternating A/B
pairs. The independent gen_server confirmation uses fourteen pairs in each
phase. Measured children share one verified core; orchestration uses another.
The powersave governor is unchanged, with builds, tests and other heavy agent
work stopped. Raw captures and diagnostic text stay outside the repositories.

CPU is child wait4 user plus system time, including startup and shutdown.
Hardware instructions are user-only and include the common wait4 wrapper and
inherited child. No startup estimate is subtracted. Values are medians; sample
ranges are observed minima/maxima, not confidence intervals. Whole-command
peak RSS is not parked-process PSS or a density result.

| Original command | Parent CPU (s) | Selected CPU (s) | CPU change | Instruction change | A/A CPU change |
| --- | ---: | ---: | ---: | ---: | ---: |
| `jit_callext_a:run(100000000,0)` | 1.444130 | 1.093411 | -24.29% | -30.99% | -0.10% |
| `callext_bif_loop:run(5000000,[0])` | 0.101009 | 0.100354 | -0.65% | +0.01% | +0.22% |
| `callext_bif_loop:run(200000000,[0])` | 0.835829 | 0.837460 | +0.20% | +0.01% | -0.35% |
| `ring:run(1000,750000)` | 3.824467 | 3.848170 | +0.62% | -0.001% | +0.56% |
| `ping_pong_bench:run(300000)`, confirmation | 14.875319 | 15.084884 | +1.41% | +0.0003% | -0.64% |

External-call CPU ranges are disjoint: 1.440233 to 1.454707 seconds versus
1.083828 to 1.121030. Every candidate sample is below every parent sample.
Sibling activity has zero median on both legs; maxima are below 1.7%.
One parent A/A outlier does not affect that matched A/B separation. Append
and ring ranges overlap; ring's change closely follows its A/A control.

The first gen_server campaign finds +1.69% CPU; confirmation finds +1.41%
with nearly identical instructions. Confirmation CPU ranges overlap:
14.754729 to 15.121004 versus 14.821792 to 15.611558 seconds. Eleven of its
fourteen paired CPU differences are positive. Mean sibling activity is
0.19%/0.26%, with maxima below 0.6%. Treat this repeated direction as a small
CPU regression, not a demonstrated speedup or an environmental dismissal.
The source and measurements do not isolate its cause. The selected change
accepts that control tradeoff for the clear native-call work reduction;
gen_server attribution remains open.

The direct historical external-call comparison measures 0.451008 versus
1.092329 seconds, or 2.42x CPU and 1.73x instructions. CPU ranges are disjoint:
0.439406 to 0.462719 versus 1.087537 to 1.095904 seconds. Historical A/A CPU
change is -0.10%. This improves the row but does not establish recovery.

## Correctness and limits

The sealed loader lends only the exact authenticated internal-body definition.
The existing binding, callable activation and uninterrupted reader loan retain
its code and initialized banks. The public entry keeps malformed-context
refusal. Dynamic source, successor, epoch, budget, debit, nonoverlap, receipt
and escape checks remain; the finished-CLIF verifier independently checks the
private call arguments. No new child admission or runtime authority is added.

All 224 JIT library tests, the selected-lowering integration control and 176
object-loader tests pass. Strict default and object-loader lint, no-default
compilation, formatting and documentation integrity also pass. Controls cover
real native child yield, opaque banks, non-Small refusal and argument mutation.
Independent Luna and fresh Sol reviews are clean.
This focused comparison does not refresh the full basket, qualify broad native
coverage, or establish message throughput, young-only collection, density,
startup, scaling or final release acceptance.
