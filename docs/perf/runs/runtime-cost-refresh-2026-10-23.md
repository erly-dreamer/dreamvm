# Selected runtime costs, 2026-10-23

The five measured commands remain above the coherent pre-C1/C3 default's CPU
cost. This refresh covers the published slot-request, typed heap-lender,
ordinary occupancy and local MONITOR changes. The BIF/tuple, preserving-Minor
and owned-decoding batches are outside this frozen source. It does not establish
full-basket recovery or release acceptance.

## Products

The [historical summary](pre-c1-c3-baseline-summary.md) selects the coherent
August 2 default, including its retained native counter lowering. Current
pinned OTP remains the semantic oracle.

| Identity | Historical reconstruction | Published candidate |
| --- | --- | --- |
| DREAM | `1461a5bf5709fbff8ef985ed188cf004e5c6d568` | `f6ca26c34c1488c13decf2d8089739c59fddbfb3` |
| erly | `9fdd1a60d8cc555a267cdb044780d63b4ceef442` | `28b5acf58fdad2925a9443cb035a42e8a4ac2ecb` |
| Rust | 1.94.0 | 1.95.0 |
| Embedded OTP | 29.0.1 | 29.0.5 |
| Embedded Elixir | 1.20.2-otp-29 | 1.20.3-otp-29 |
| CLI features | unsafe-arena, embedded-otp, embedded-elixir, embedded-source, unsafe-jit, alloc-jemalloc | embedded-otp, embedded-elixir, embedded-source, alloc-jemalloc |

These are each product's defaults; the unsafe features are historical-only.
Both products use ordinary optimized release builds with locked dependencies,
embedded OTP, Elixir and source, and jemalloc. No test observation, extra
RUSTFLAGS or profiling instrumentation is enabled. The historical executable's
SHA-256 is `7a75797b69d6d52795ce846179f2a960f2f173e6b7fe42ee7e9f2ad7dc0cd97f`;
the candidate's is
`cbe2ba419820478909ad7b00db7ef31709bc40f82aa2cf0932c332ed76caa333`.

The historical executable is rebuilt from the recorded DREAM and erly source
with its original toolchain. It is neither the original August executable nor
the earlier October 22 reconstruction. This is a same-host comparison of the
recorded source/build class, not a reproduction of historical absolute timings.
Toolchain, embedded runtime and native feature composition differ, so the
result is their combined product cost, not an isolated C1/C3 counterfactual.

## Method

Both sides consume the same frozen BEAM fixtures. Stock OTP 29.0.5 checks the
complete expected stdout for each input. Every measured invocation must exit
successfully and match those bytes, including newlines.

Each command has symmetric warmups, seven A/A pairs and seven alternating A/B
pairs through `scripts/perf-fixed-compare.py`, with a 90-second process-group
deadline. Builds, tests and other heavy agent jobs are held. Both products run
on the same selected core; orchestration runs elsewhere. The powersave
governor stays unchanged, and measured SMT sibling activity remains below
0.7% over each case.

CPU is direct child user plus system time from `wait4`. RSS is that same
child's peak resident set. Both include startup and shutdown; there is no
cross-workload boot subtraction. Hardware instructions and cycles are
user-only perf counters around the common Python wait4 wrapper and inherited
child. Counters must cover at least 99.5% of their requested interval.

Historical A/A median CPU differences range from -3.44% on the short 5M append
command to +0.59%. All historical/candidate CPU ranges are disjoint, with higher
candidate cost; the large losses are clear despite short-command noise.

## Historical comparison

Values are medians. Cost is candidate divided by historical, so lower is
better and 1.00x is parity. Peak RSS is whole-command memory, not parked-process
density or live heap occupancy.

| Workload | Historical CPU (s) | Candidate CPU (s) | CPU cost | Instruction cost | Historical / candidate RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Ring, 1,000 x 750K | 0.86531 | 3.87114 | 4.47x | 3.68x | 84.43 / 216.19 |
| gen_server, 300K | 2.95037 | 14.99267 | 5.08x | 3.55x | 159.68 / 165.53 |
| Append call, 5M | 0.03261 | 0.25981 | 7.97x | 8.30x | 84.78 / 138.96 |
| Append call, 200M | 0.54063 | 7.15983 | 13.24x | 9.50x | 84.11 / 138.95 |
| ETF roundtrip, 500 | 0.73147 | 5.62151 | 7.69x | 8.62x | 88.47 / 157.11 |

The [October 22 refresh](runtime-basket-refresh-2026-10-22.md) remains the
older complete CPU comparison. This table refreshes only the commands shown;
its values must not be combined with other frozen products to claim a new
complete basket or sum component gains.

## Progress against the pre-batch control

A separate campaign compares the same candidate with DREAM
`4dc960ad519bf9be47daaba3741c1244347355f5`, using the same erly, Rust,
embedded runtime and default features as the candidate. The control executable's
SHA-256 is `40f4fbf52896a6f0beebafd5368a156eca2411236f9f71a70ec8f87ebec031c8`.
Inputs, warmups, seven-pair A/A and A/B method, output checks and metric scopes
are unchanged. These are progress measurements, not the historical recovery
reference. Changes are candidate relative to control; negative means lower
cost.

| Workload | Before CPU (s) | Candidate CPU (s) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| Ring, 1,000 x 750K | 3.93434 | 3.87157 | -1.60% | -0.98% |
| gen_server, 300K | 14.18264 | 14.82348 | +4.52% | +1.23% |
| Append identity call, 5M | 0.25906 | 0.25930 | +0.09% | -0.02% |
| Append identity call, 200M | 7.20898 | 7.16503 | -0.61% | 0.00% |
| ETF roundtrip, 500 | 7.54532 | 5.62172 | -25.49% | -36.00% |

ETF's CPU ranges are disjoint: 7.53875-7.59566 seconds before and
5.60353-5.64082 seconds after. Its A/A median CPU difference is -0.20%.
This is a clear improvement on the complete roundtrip. Ring's small CPU
improvement has overlapping ranges; both append commands are practical ties.
Whole-command median RSS changes range from -1.94% to +2.12%, without a
general footprint or density improvement claim.

gen_server is a measured regression. All seven paired CPU comparisons are
higher for the candidate. An independent confirmation adds three A/A and
three A/B pairs under one-second host-load monitoring. Its control/candidate
CPU medians are 14.30818 / 14.84444 seconds (+3.75%), with disjoint ranges
14.26482-14.39653 / 14.62860-15.09382 seconds. A/A CPU differs by -0.44%;
candidate instructions rise 1.23% and cycles 3.59%. Host CPU idle stays between
95% and 99%, with no swap traffic. The confirmation is reported separately,
not pooled with or substituted for the primary samples.

These observations support an ETF win, near-flat ring/append results, and a
small gen_server loss. They do not isolate the contribution of each mechanism
in the published batch. The gen_server loss needs attribution and further
work; it is not dismissed as environmental noise. All five commands still
need substantial improvement against the historical reference.

## Replay inputs

`F` names a frozen copy of `crates/dreamvm-test-fixtures/fixtures`. Every DREAM
row uses `--pa "$F"`; gen_server additionally uses `--pa "$F/otp"`. Every OTP
oracle uses `+S 1:1 +sbwt none -noshell -pz "$F" -pz "$F/otp"` and prints the
expression with `io:format("~p~n", [Result])` before halting. Appending those
paths keeps the oracle's own kernel modules ahead of colliding fixture names.

| Row | CLI arguments before code-path flags | OTP expression |
| --- | --- | --- |
| Ring | `run "$F/ring.beam" ring:run/2 1000 750000` | `ring:run(1000,750000)` |
| gen_server | `run "$F/ping_pong_bench.beam" ping_pong_bench:run/1 300000` | `ping_pong_bench:run(300000)` |
| Append identity, 5M | `run "$F/callext_bif_loop.beam" callext_bif_loop:run/2 5000000 '[0]'` | `callext_bif_loop:run(5000000,[0])` |
| Append identity, 200M | `run "$F/callext_bif_loop.beam" callext_bif_loop:run/2 200000000 '[0]'` | `callext_bif_loop:run(200000000,[0])` |
| ETF | `run "$F/subsys_etf.beam" subsys_etf:run/1 500` | `subsys_etf:run(500)` |

Use `--expected-stdout`, `--task-cpu wait4-total`, `--peak-rss`, `--reps 7`
and `--timeout 90` on the fixed comparator. Raw session captures stay outside
the repositories. Full subsystem, application/compiler, startup, density,
scaling and Rust/BEAM composition measurements remain required by the
[performance plan](../../plans/otp-performance-gap-closure.md).
