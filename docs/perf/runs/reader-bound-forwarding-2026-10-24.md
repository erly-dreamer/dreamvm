# Reader-bound BIF forwarding, 2026-10-24

The ordinary integer product continues a canonically qualified append identity
case within its current native reader. On the original append workloads this
uses 61.6% less child CPU at 5M iterations and 88.2% less at 200M than the
published parent. Both remain slower than the coherent pre-C1/C3 reference.
The final frozen build's external-call control is near flat. This is a focused
product comparison, not full-basket recovery.

## Products and inputs

| Product | DREAM | Executable SHA-256 |
| --- | --- | --- |
| Published parent | `2a330ad085154579d4e8817d2ca0dc93a6b716eb` | `630e0fbc9c806a196d9b9a294a3c12e36ce52aaf0987b2c9c342eb528e7789ba` |
| Selected forwarding | `d0f0b33aa2ba19cdd2f647a93466d0de606ddc43` | `d854cd955f854306b0fbeae1f87c90bf8e48e446af3d917914bd29a719703e26` |

Both use erly `28b5acf58fdad2925a9443cb035a42e8a4ac2ecb`, Rust 1.95.0,
embedded OTP 29.0.5 and Elixir 1.20.3-otp-29, ordinary default CLI features,
and `cargo build --release --locked -p dreamvm-cli`. No experiment,
test-observation, profiling feature or compiler/profile override is enabled.
The immutable target is created only after successful canonical binding;
entries without forwarding begin with a null target. Schema 5 and its 40-byte
code prefix are the sole selected integer layout.

The historical executable is the source/build-class reconstruction recorded
in the [complete CPU refresh](runtime-cost-refresh-2026-10-24.md): DREAM
`1461a5bf5709fbff8ef985ed188cf004e5c6d568`, erly
`9fdd1a60d8cc555a267cdb044780d63b4ceef442`, Rust 1.94.0, embedded OTP
29.0.1 and Elixir 1.20.2-otp-29, with its original default unsafe features.
Its SHA-256 is
`7a75797b69d6d52795ce846179f2a960f2f173e6b7fe42ee7e9f2ad7dc0cd97f`.
This is not the original August executable or an isolated C1/C3 counterfactual.

All products consume the same frozen original fixtures. The append input is
the original two-export fixture, not the expanded runtime regression fixture;
its SHA-256 is
`b58b464958df29151758a0b83cdab7d85346e6ea07053d6bf91c8af70439ed04`.
The commands and arguments below retain the original work. Pinned OTP 29.0.5
supplies complete expected stdout; every invocation matches those bytes and
exits successfully.

## Method

Use `scripts/perf-fixed-compare.py` with `--task-cpu wait4-total`, `--peak-rss`,
`--expected-stdout`, `--reps 7` and `--timeout 90`. Each command receives two
symmetric warmups, seven A/A pairs and seven alternating A/B pairs. The
external-call control uses fourteen A/A and fourteen A/B pairs. Raw captures,
frozen executables and diagnostic profiles stay outside the repositories.

Both legs use the same verified core, with orchestration on another core and
an unchanged powersave governor. Builds, tests and other heavy agent work are
stopped during timing. Weighted sibling activity on long append is 0.16% per
leg, on the external control 0.32%/0.37%, and on historical long append
0.49%/0.32%. Short-command tick samples are coarse; parent short append shows
3.08%/0.88%. The large append separation and instruction reduction are clear
despite that imbalance. All hardware counter rows have 100% coverage.

CPU is the direct child's wait4 user plus system time, including startup and
shutdown. User-only hardware instructions and cycles include the common
Python wait4 wrapper and inherited child. RSS is whole-command peak, not
parked-process PSS or density. No startup estimate is subtracted. Values are
medians; ranges below are observed sample minima/maxima, not confidence intervals.

## Against the published parent

| Original command | Parent CPU (s) | Selected CPU (s) | CPU change | Instruction change | A/A CPU change |
| --- | ---: | ---: | ---: | ---: | ---: |
| `callext_bif_loop:run(5000000,[0])` | 0.258642 | 0.099282 | -61.61% | -70.37% | +0.86% |
| `callext_bif_loop:run(200000000,[0])` | 7.010793 | 0.829900 | -88.16% | -83.39% | -0.30% |
| `jit_callext_a:run(100000000,0)` | 1.454189 | 1.453237 | -0.07% | +0.04% | -0.26% |
| `fib:fib(37)` | 0.201274 | 0.196747 | -2.25% | -0.02% | -1.14% |

Append CPU ranges are disjoint: 256.08 to 269.68 versus 96.81 to 103.15 ms
at 5M, and 6971.46 to 7077.33 versus 823.79 to 833.43 ms at 200M.
The external control's ranges overlap (1442.46 to 1533.40 versus 1447.90 to
1462.62 ms); treat its result as near flat. Fibonacci ranges are disjoint,
but nearly unchanged instructions and its short duration do not establish a
new algorithmic gain. Parent/selected append peak RSS is 147.30/149.63 MiB
at 5M and 148.72/149.06 MiB at 200M, with overlapping ranges.

An earlier version reproducibly cost about 2% more CPU on the external
control after a fourteen-pair confirmation. Source inspection found no new
per-call forwarding guards on that non-BIF edge. The final source removes
unconditional inactive-target initialization and unnecessary interior
mutability, and its frozen build measures near flat. This simplification is
useful, but the comparisons do not isolate the reason for the difference
between the builds.

## Against pre-C1/C3

| Original append input | Historical CPU (s) | Selected CPU (s) | CPU cost | Instruction cost | Historical / selected RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| 5M, `[0]` | 0.031229 | 0.098106 | 3.14x | 2.40x | 84.55 / 149.37 |
| 200M, `[0]` | 0.535764 | 0.831626 | 1.55x | 1.50x | 84.57 / 150.32 |

CPU ranges are disjoint: 30.15 to 34.36 versus 94.07 to 100.84 ms at 5M,
and 532.19 to 538.21 versus 828.20 to 836.17 ms at 200M. Historical A/A CPU
changes are +3.71% and +0.87%; short-command startup variability remains
visible. Both rows and whole-command RSS still exceed the reference.

## Correctness and limits

The original BIF remains the only forwarding provider. Generated continuation
checks current operands, source, successor, callable epoch, live trace and
debugger state, and strict remaining reductions before paying the original
debit once. Dynamic costs retain host projection. The target cannot outlive
its reader. [ADR 0064](../../decisions/0064-repeated-pure-bif-forwarding.md)
owns that contract.

All 470 affected integer/scoped/interpreter/native-code library tests pass on
the selected source, including live observers, dynamic costs, exact-budget
fallback, committed collection/rebind, reload and machine-child consumers.
Independent Luna and final Sol source reviews are clean. Focused semantic
controls compare exact output and reductions with the interpreter and OTP;
timing itself does not establish those invariants.

This run refreshes two historical CPU rows and two parent controls. Other
rows retain their earlier measured source boundaries. It does not qualify
general BIF speed, mailbox throughput, young-only collection, resident density,
scaling, startup recovery or final release acceptance.
