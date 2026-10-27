# Published runtime CPU refresh, 2026-10-27

All seventeen retained CPU commands remain above the reconstructed coherent
pre-C1/C3 reference. Every historical/candidate CPU range is disjoint, with
higher current cost. The published ownership and correctness work does not
establish performance recovery.

## Frozen products and inputs

| Identity | Historical reconstruction | Published product |
| --- | --- | --- |
| DREAM | `1461a5bf5709fbff8ef985ed188cf004e5c6d568` | `d37f9d34ce2a730de6d01e4eb5d6dd9513ac2554` |
| erly | `9fdd1a60d8cc555a267cdb044780d63b4ceef442` | `28b5acf58fdad2925a9443cb035a42e8a4ac2ecb` |
| Rust | 1.94.0 | 1.95.0 |
| Embedded OTP | 29.0.1 | 29.0.5 |
| Embedded Elixir | 1.20.2-otp-29 | 1.20.3-otp-29 |
| CLI features | original default unsafe-arena, unsafe-jit, embedded-otp, embedded-elixir, embedded-source, alloc-jemalloc | default embedded-otp, embedded-elixir, embedded-source, alloc-jemalloc |

The historical executable SHA-256 is
`7a75797b69d6d52795ce846179f2a960f2f173e6b7fe42ee7e9f2ad7dc0cd97f`;
the current executable SHA-256 is
`11edbac83065aeb0777306ae911ba048511ae0f3fde5757a3f58ff9bb021c8be`.
The current build uses `cargo build --release --locked -p dreamvm-cli --bin
dreamvm`, without profiling, test-observation, private experiment, RUSTFLAGS or
profile overrides. Historical unsafe options describe only that reconstruction.

The historical side is rebuilt from the coherent August source and original
build class, not the original August executable. This is a same-host product
comparison across their recorded toolchains and embedded runtimes, not an
isolated C1/C3 counterfactual or a selection of per-row historical minima.
The [preserved reference](pre-c1-c3-baseline-summary.md) owns that distinction.

Both products load identical frozen inputs. The sorted relative-path SHA-256
manifest covers 568 BEAM files, including fixture OTP helpers; its aggregate is
`ce54fe19316da106e8a5a18f69112c6e7f64551cf83535adb24e2fbafecdfc0b`.
Pinned OTP 29.0.5 supplies complete expected stdout, including newlines. All
measured invocations match those bytes and exit successfully. OTP is the
semantic oracle here, not a timed performance leg.

## Measurement

Each row uses symmetric warmups, seven A/A pairs and seven alternating A/B
pairs through `scripts/perf-fixed-compare.py`, with a 90-second process-group
deadline, `--task-cpu wait4-total`, `--peak-rss` and `--expected-stdout`.
Builds and tests have stopped. Both products use one verified core,
orchestration uses another, and the powersave governor is unchanged.
Raw captures and host details stay outside the repositories.

CPU is the direct child's wait4 user plus system time, including startup and
shutdown. User-only instructions and cycles cover the common Python wrapper
and inherited child. No startup estimate is subtracted. RSS is command peak,
not parked-process PSS, live heap occupancy or density. Configured counter
workers are workload inputs, not proof of scheduler placement or scaling.

Counters have 100% coverage. Historical A/A CPU median differences span
-2.99% to +4.14%; short commands are more sensitive to fixed overhead and
noise. Values below are medians; recorded ranges are observed sample minima
and maxima, not confidence intervals.

For replay, set `BASELINE` and `CANDIDATE` to the verified frozen executables,
`FIXTURES` to the frozen fixture tree, and `WORKDIR` to session scratch outside
the repositories. Select distinct verified measurement and control cores.
The gen_server row needs the frozen OTP-helper directory as an additional
code path; other rows use the fixture root alone.

```bash
oracle_erl="$(mise where erlang)/bin/erl"
"$oracle_erl" +S 1:1 +sbwt none -noshell \
  -pz "$FIXTURES" -pz "$FIXTURES/otp" \
  -eval 'io:format("~p~n", [ping_pong_bench:run(300000)]), erlang:halt(0).' \
  > "$WORKDIR/gen_server.stdout"
taskset -c "$CONTROL_CPU" python3 scripts/perf-fixed-compare.py \
  --baseline "$BASELINE" --candidate "$CANDIDATE" --cpu "$MEASURE_CPU" \
  --reps 7 --timeout 90 --task-cpu wait4-total --peak-rss \
  --expected-stdout "$WORKDIR/gen_server.stdout" \
  --output "$WORKDIR/gen_server.json" \
  -- run "$FIXTURES/ping_pong_bench.beam" ping_pong_bench:run/1 300000 \
  --pa "$FIXTURES" --pa "$FIXTURES/otp"
```

Replay the other rows with their corresponding fixture, MFA arity and arguments
from the table. Check the quiet window and governor separately; the harness
does not certify them.

## Historical comparison

Cost is current divided by historical; lower is better.

| Workload and arguments | Historical CPU (s) | Current CPU (s) | CPU cost | Instruction cost | Historical / current RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| `ring:run(1000,750000)` | 0.84182 | 3.46542 | 4.117x | 3.980x | 99.78 / 215.82 |
| `ring:run(1000,100000)` | 0.12855 | 0.64702 | 5.033x | 5.639x | 99.60 / 214.52 |
| `ping_pong_bench:run(300000)` | 2.96132 | 15.83358 | 5.347x | 3.947x | 174.19 / 185.62 |
| `ping_pong_bench:run(10000)` | 0.11915 | 0.68331 | 5.735x | 5.475x | 100.39 / 160.73 |
| `callext_bif_loop:run(5000000,[0])` | 0.02758 | 0.16929 | 6.138x | 5.996x | 99.23 / 157.68 |
| `callext_bif_loop:run(200000000,[0])` | 0.53228 | 0.90004 | 1.691x | 1.618x | 99.02 / 158.52 |
| `jit_callext_a:run(5000000,0)` | 0.03443 | 0.19900 | 5.780x | 4.555x | 98.29 / 157.04 |
| `jit_callext_a:run(100000000,0)` | 0.44333 | 1.08463 | 2.447x | 1.861x | 98.28 / 158.60 |
| `subsys_counters:run(4,500000)` | 0.11387 | 0.32241 | 2.831x | 2.992x | 99.88 / 159.96 |
| `subsys_counters:run(4,3000000)` | 0.61133 | 1.15458 | 1.889x | 1.895x | 98.94 / 160.72 |
| `subsys_binparse:run(1048576,20)` | 0.22220 | 1.18884 | 5.350x | 4.357x | 109.73 / 182.38 |
| `subsys_binparse:run(1048576,200)` | 2.07275 | 10.51906 | 5.075x | 3.786x | 121.95 / 181.64 |
| `fib:fib(35)` | 0.06096 | 0.19788 | 3.246x | 3.109x | 99.49 / 157.52 |
| `fib:fib(37)` | 0.13270 | 0.27068 | 2.040x | 1.946x | 99.75 / 158.48 |
| `rec_mutual:mf(40)` | 0.57055 | 0.69174 | 1.212x | 1.307x | 99.36 / 158.12 |
| `jit_tailchain:run(100000000)` | 0.11345 | 0.21025 | 1.853x | 2.295x | 97.76 / 159.67 |
| `subsys_etf:run(500)` | 0.71880 | 5.62718 | 7.829x | 8.754x | 104.64 / 179.09 |

No CPU row reaches historical parity. Mutual recursion is nearest at 1.212x;
ETF is furthest at 7.829x. This is the complete seventeen-command CPU screen,
not qualification of every original workload or metric family.

The [performance plan](../../plans/otp-performance-gap-closure.md) retains
original startup-subtracted counters, wall workloads, socket/TLS, compression,
timers, compiler, distribution, memory, interop and scaling qualification.
The full workspace sweep has not been repeated after the focused repairs, and
final DREAM and erly preflights remain outstanding. These results do not
establish full performance recovery.
