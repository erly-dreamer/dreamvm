# Published runtime CPU refresh, 2026-10-27

All seventeen retained CPU commands remain above the reconstructed coherent
pre-C1/C3 reference. Every historical/candidate CPU range is disjoint, with
higher current cost. The published ownership and correctness work does not
establish performance recovery. A matched previous-product comparison below
separates its progress from the historical gap.

## Frozen products and inputs

| Identity | Historical reconstruction | Published product |
| --- | --- | --- |
| DREAM | `1461a5bf5709fbff8ef985ed188cf004e5c6d568` | `2787f98f4a97e5ee8a2a4ae09c7cdc03821ffc30` |
| erly | `9fdd1a60d8cc555a267cdb044780d63b4ceef442` | `28b5acf58fdad2925a9443cb035a42e8a4ac2ecb` |
| Rust | 1.94.0 | 1.95.0 |
| Embedded OTP | 29.0.1 | 29.0.5 |
| Embedded Elixir | 1.20.2-otp-29 | 1.20.3-otp-29 |
| CLI features | original default unsafe-arena, unsafe-jit, embedded-otp, embedded-elixir, embedded-source, alloc-jemalloc | default embedded-otp, embedded-elixir, embedded-source, alloc-jemalloc |

The historical executable SHA-256 is
`7a75797b69d6d52795ce846179f2a960f2f173e6b7fe42ee7e9f2ad7dc0cd97f`;
the current executable SHA-256 is
`b0af824edfd0ed26909908c5f3a51b5db541c9ea6fef2bc2a12a604f4c8c4f3a`.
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

Counters have 100% coverage. Historical A/A CPU deltas span -1.30% to +1.69%.
Weighted SMT sibling activity across A/B windows is 0.51% for historical legs
and 0.34% for current legs. Short-command tick resolution limits individual
utilization estimates. Values below are medians; recorded ranges are observed
sample minima/maxima, not confidence intervals.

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
| `ring:run(1000,750000)` | 0.82354 | 5.47799 | 6.65x | 4.10x | 98.44 / 401.93 |
| `ring:run(1000,100000)` | 0.12554 | 0.93961 | 7.48x | 5.78x | 98.38 / 401.65 |
| `ping_pong_bench:run(300000)` | 2.91760 | 18.00482 | 6.17x | 3.99x | 173.43 / 177.46 |
| `ping_pong_bench:run(10000)` | 0.12017 | 0.76538 | 6.37x | 5.51x | 99.04 / 156.57 |
| `callext_bif_loop:run(5000000,[0])` | 0.02717 | 0.17276 | 6.36x | 6.00x | 97.90 / 153.15 |
| `callext_bif_loop:run(200000000,[0])` | 0.53370 | 0.90737 | 1.70x | 1.62x | 98.17 / 151.64 |
| `jit_callext_a:run(5000000,0)` | 0.03850 | 0.21548 | 5.60x | 4.56x | 97.26 / 153.52 |
| `jit_callext_a:run(100000000,0)` | 0.44113 | 1.25105 | 2.84x | 1.87x | 96.88 / 152.81 |
| `subsys_counters:run(4,500000)` | 0.11418 | 0.33319 | 2.92x | 3.00x | 98.51 / 155.09 |
| `subsys_counters:run(4,3000000)` | 0.61257 | 1.19029 | 1.94x | 1.90x | 98.43 / 155.95 |
| `subsys_binparse:run(1048576,20)` | 0.22241 | 1.21577 | 5.47x | 4.36x | 108.82 / 179.16 |
| `subsys_binparse:run(1048576,200)` | 2.08077 | 10.61205 | 5.10x | 3.79x | 120.84 / 179.02 |
| `fib:fib(35)` | 0.06058 | 0.20122 | 3.32x | 3.11x | 98.55 / 153.54 |
| `fib:fib(37)` | 0.13733 | 0.27684 | 2.02x | 1.95x | 96.55 / 153.70 |
| `rec_mutual:mf(40)` | 0.57207 | 0.69807 | 1.22x | 1.31x | 98.39 / 153.69 |
| `jit_tailchain:run(100000000)` | 0.11359 | 0.21494 | 1.89x | 2.30x | 96.66 / 152.72 |
| `subsys_etf:run(500)` | 0.71858 | 6.62949 | 9.23x | 9.89x | 101.62 / 172.62 |

No CPU row reaches historical parity. Mutual recursion is nearest at 1.22x;
ETF is furthest at 9.23x. This is the complete seventeen-command CPU screen,
not qualification of every original workload or metric family.

## Previous published product

The control is the previously measured published child-body product, DREAM
`f36b28382325c1d20e4ece65d68608051a5d8749`, executable SHA-256
`4e08d1cfa4465f06cfd758161a2f90043d213a5cf6cb1fa7166b3dfb83f65ec3`.
It shares the current product's erly, toolchains, embedded runtimes and ordinary
release feature set. Both sides consume the same frozen inputs and complete
current-OTP output checks, using the method above. This is a separate campaign,
not pooled with the historical comparison.

| Original command | Previous CPU (s) | Current CPU (s) | CPU change | Instruction change | A/A CPU change |
| --- | ---: | ---: | ---: | ---: | ---: |
| `ring:run(1000,750000)` | 3.898159 | 5.460483 | +40.08% | +9.89% | -0.00% |
| `ping_pong_bench:run(300000)` | 14.816980 | 18.159788 | +22.56% | +9.65% | +0.21% |
| `callext_bif_loop:run(5000000,[0])` | 0.092201 | 0.174856 | +89.65% | +162.43% | -0.33% |
| `callext_bif_loop:run(200000000,[0])` | 0.824763 | 0.901551 | +9.31% | +8.27% | +0.01% |
| `jit_callext_a:run(100000000,0)` | 1.083074 | 1.254863 | +15.86% | +8.45% | +0.01% |
| `subsys_etf:run(500)` | 5.562318 | 6.617378 | +18.97% | +17.18% | -0.18% |

Every current CPU sample exceeds every previous-product sample in each row.
All seven paired CPU differences are positive in all six controls; instructions
also increase. A/A CPU drift spans -0.33% to +0.21%. Weighted sibling activity
is 0.23% versus 0.27%. These are repeatable product regressions under the stated
controls, not a noise dismissal or a gain canceled by another row.

The two append lengths rise by roughly 77 to 83 ms of whole-command CPU. That
suggests a fixed surrounding cost worth attributing, but does not isolate boot
or permit subtracting it. Ring peak RSS rises from 240.99 to 403.48 MiB in this
matched campaign; gen_server falls from 186.50 to 177.31 MiB. Neither is a
parked-process density result. Source inspection and profiles below motivate
the next cut; they do not fully attribute these regressions.

## Attribution and next work

A separate ordinary-release gen_server profile matches the complete pinned-OTP
answer and records no lost samples. At 199 Hz user-cycle sampling with a 16 KiB
DWARF user call chain, the owner-transfer service accounts for 6.09% of sampled
self cost. Its disassembly reserves and probes roughly 1.07 MiB of stack before
checking whether custody exists. Most samples inside that symbol land in the
probe loop and return. Vector memory-copy instructions also appear prominently.
These observations identify work to remove, not a measured candidate gain.

Source and debug-layout inspection trace repeated bulk to inline detach
session/cancellation state, including inactive process holders, combined trace
retirement and preadmitted terminal storage. Debug sizes do not establish
ordinary-release ABI, live allocation, or process density. The next ownership
cut must preserve fallible admission, exact typed transfer and rollback, and
post-lease cancellation; merely allocating during failure cleanup is invalid.

The [performance plan](../../plans/otp-performance-gap-closure.md) retains
original startup-subtracted counters, wall workloads, socket/TLS, compression,
timers, compiler, distribution, memory, interop and scaling qualification.
Young-only collection, semantic copy debit and density remain unfinished.
The current correctness gate and focused failure repairs do not establish
final green preflights or full performance recovery.
