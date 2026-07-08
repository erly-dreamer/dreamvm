# Status throughput after process JIT gate, 2026-07-08

## Question

After the first process-op JIT receive/send subset was gated default-off, what
does the integrated `perf-throughput.sh` status run say about the committed
release binary?

## Command

```bash
DREAM_BIN=/home/devuser/projects/dreamvm/target/release/dreamvm REPS=11 WARMUP=1 scripts/perf-throughput.sh
```

The binary was rebuilt after the `DREAM_JIT_PROCESS_OPS` gate. The Erlang
oracle was the mise-pinned OTP 29 runtime.

## Environment

| field | value |
| --- | --- |
| DREAM binary | `/home/devuser/projects/dreamvm/target/release/dreamvm` |
| Erlang oracle | mise OTP 29 |
| timed reps | 11 |
| warm-up reps | 1 |
| host | Linux x86_64, 32 CPUs |
| DREAM floor | 17.65 ms |
| pass bar | compute ratio <= 1.5x |

## Result

All covered workloads produced matching results on DREAM and C-BEAM.

| workload | D-raw ms | C-raw ms | D-cmp ms | C-cmp ms | ratio | status |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| ring | 22.43 | 113.33 | 4.78 | 1.89 | 2.53x | FAIL |
| sieve | 22.19 | 114.49 | 4.54 | 0.52 | 8.78x | FAIL |
| factorial | 248.98 | 767.18 | 231.33 | 639.85 | 0.36x | PASS |
| fib | 92.20 | 175.96 | 74.55 | 49.40 | 1.51x | FAIL |
| gen_server | 29.87 | 122.48 | 12.22 | 1.74 | 7.02x | FAIL |
| mutual | 38.25 | 130.14 | 20.60 | 11.39 | 1.81x | FAIL |
| tailchain | 22.22 | 122.44 | 4.57 | 5.34 | 0.85x | PASS |
| callext | 51.33 | 152.26 | 33.68 | 28.41 | 1.19x | PASS |
| callext_bif | 53.04 | 155.45 | 35.39 | 32.45 | 1.09x | PASS |

## Interpretation

The default-off gate restores the integrated status picture after the negative
process-op JIT experiment. `ring` remains around the recent process/scheduler
floor at 2.53x, and `gen_server` remains a process row at 7.02x.

`tailchain`, `callext`, and `callext_bif` are inside the bar. `fib` is barely
outside at 1.51x in this run, while `mutual` is still outside at 1.81x. That
keeps the next compute work focused on generated recursive bodies, and the
next process work focused on native current-process slot state or typed/raw
receive state.
