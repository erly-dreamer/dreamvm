# Status throughput after pending-work index, 2026-07-08

## Question

After the scheduler pending-work index landed, what does the integrated
`perf-throughput.sh` status run say about the main release binary?

## Command

```bash
DREAM_BIN=target/release/dreamvm REPS=11 WARMUP=1 scripts/perf-throughput.sh
```

The binary was the current release `dreamvm-cli` executable. The Erlang oracle
was the mise-pinned OTP 29 runtime.

## Environment

| field | value |
| --- | --- |
| DREAM binary | `target/release/dreamvm` |
| Erlang oracle | mise OTP 29 |
| timed reps | 11 |
| warm-up reps | 1 |
| host | Linux x86_64, 32 CPUs |
| DREAM floor | 18.56 ms |
| pass bar | compute ratio <= 1.5x |

## Result

All covered workloads produced matching results on DREAM and C-BEAM.

| workload | D-raw ms | C-raw ms | D-cmp ms | C-cmp ms | ratio | status |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| ring | 22.90 | 111.63 | 4.34 | 1.38 | 3.14x | FAIL |
| sieve | 21.07 | 113.02 | 2.51 | 0.50 | 5.03x | FAIL |
| factorial | 247.93 | 654.70 | 229.36 | 527.07 | 0.44x | PASS |
| fib | 145.83 | 175.16 | 127.26 | 53.62 | 2.37x | FAIL |
| gen_server | 30.53 | 113.10 | 11.97 | 1.75 | 6.86x | FAIL |
| mutual | 46.80 | 126.78 | 28.24 | 11.18 | 2.53x | FAIL |
| tailchain | 30.01 | 121.68 | 11.44 | 5.31 | 2.16x | FAIL |
| callext | 55.63 | 133.66 | 37.07 | 28.43 | 1.30x | PASS |
| callext_bif | 55.27 | 145.89 | 36.70 | 32.45 | 1.13x | PASS |

## Interpretation

The integrated release run confirms that the pending-work index moved the
status suite, not just the amplified `ring:run/2 1000 50000` focused A/B.
The `ring` row moved from 8.89x in the previous REPS=11 status run to 3.14x.
The DREAM compute time moved from 16.77 ms to 4.34 ms.

The `callext` and `callext_bif` rows remain inside the 1.5x bar. The remaining
JIT-shaped misses are `fib`, `mutual`, and `tailchain`. `gen_server` still
looks scheduler and mailbox dominated. `sieve` improved in this run, but its
absolute DREAM compute is only 2.51 ms and the C-BEAM compute is 0.50 ms, so
use focused counters before treating that row as a solved native-list story.
