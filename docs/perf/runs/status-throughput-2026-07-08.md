# Status throughput run, 2026-07-08

## Question

After the raw `CallExt` hot-state work and static nil append series, what does
the integrated `perf-throughput.sh` status run say about the main release
binary?

## Command

```bash
REPS=11 scripts/perf-throughput.sh
```

The script built `dreamvm-cli` in release mode and used the mise-pinned OTP 29
oracle. The build reported the existing unrelated
`dreamvm-term/src/arena_kernel.rs:243` unused `map` warning.

## Environment

| field | value |
| --- | --- |
| DREAM binary | `/home/devuser/projects/dreamvm/target/release/dreamvm` |
| Erlang oracle | mise OTP 29 |
| timed reps | 11 |
| warm-up reps | 1 |
| host | Linux x86_64, 32 CPUs |
| DREAM floor | 18.20 ms |
| pass bar | compute ratio <= 1.5x |

## Result

All covered workloads produced matching results on DREAM and C-BEAM.

| workload | D-raw ms | C-raw ms | D-cmp ms | C-cmp ms | ratio | status |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| ring | 34.97 | 122.41 | 16.77 | 1.89 | 8.89x | FAIL |
| sieve | 24.81 | 117.69 | 6.61 | 0.49 | 13.38x | FAIL |
| factorial | 244.55 | 779.08 | 226.35 | 642.85 | 0.35x | PASS |
| fib | 172.43 | 176.45 | 154.22 | 50.45 | 3.06x | FAIL |
| gen_server | 30.61 | 118.53 | 12.41 | 1.82 | 6.83x | FAIL |
| mutual | 53.43 | 135.47 | 35.23 | 11.13 | 3.17x | FAIL |
| tailchain | 38.20 | 115.56 | 20.00 | 5.37 | 3.72x | FAIL |
| callext | 61.50 | 139.30 | 43.30 | 29.09 | 1.49x | PASS |
| callext_bif | 59.85 | 145.09 | 41.65 | 32.47 | 1.28x | PASS |

## Interpretation

The integrated release run confirms the recent `CallExt` work moved the status
suite. Both `callext` and `callext_bif` are inside the 1.5x compute bar.

The remaining JIT-shaped misses are `fib`, `mutual`, and `tailchain`.
`ring` and `gen_server` are still dominated by process/scheduler work, while
`sieve` remains native list recursion.
