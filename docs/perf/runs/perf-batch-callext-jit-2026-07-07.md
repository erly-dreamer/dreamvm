# `callext_bif` gate plus JIT store-int integrated oracle

Date: 2026-07-07

## Question

After landing the combined call-profile gate and the JIT fixnum store fast path
on main, does the integrated release binary still match OTP, and which row is
now the highest-impact residual?

## Commands

```bash
just gate
cargo build --release -p dreamvm-cli
DREAM_BIN=target/release/dreamvm REPS=5 WARMUP=1 scripts/perf-throughput.sh
```

## Result

`just gate` passed on the integrated main tip. The release throughput oracle
matched OTP on every covered workload.

| workload | ratio |
| --- | ---: |
| ring | 8.50x |
| sieve | 11.98x |
| factorial | 0.37x PASS |
| fib | 9.97x |
| gen_server | 9.05x |
| mutual | 11.16x |
| tailchain | 12.29x |
| callext | 6.66x |
| callext_bif | 23.61x |

`callext_bif` remains the largest row after this batch, so the next
high-impact lane still starts there. The JIT fixnum store fast path lowered
the compute rows that repeatedly flush raw fixnums back into X registers, but
the remaining compute gap is still structural.
