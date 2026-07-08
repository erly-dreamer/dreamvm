# Scheduler Continuation Predicate Gates - 2026-07-08

## Change

Same-process continuation admission now skips the IP-trace thread-local check
when no IP-tracer port exists. The predicate already rejects continuation while
an IP-tracer port is installed, because the scheduler must flush tracer frames
at slot boundaries. With no IP tracer, queued IP-trace terms have no live port
consumer and do not need to block a compute continuation.

The same predicate also reads the default-off observability bits directly from
the VM registries:

- `msacc_enabled`
- `wall_time_enabled`
- `system_profile_active`
- `system_monitor_features`

That avoids crossing tiny helper functions in the scheduler continuation hot
path. The semantics are unchanged because these helpers are relaxed atomic
loads over the same fields.

## Focused A/B

Command shape:

```bash
scripts/perf-ab-interleaved.sh 11 \
  'mutual-before=/tmp/dreamvm-before-cont-byte-len run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam rec_mutual:mf/1 36' \
  'mutual-after=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam rec_mutual:mf/1 36' \
  'fib-before=/tmp/dreamvm-before-cont-byte-len run crates/dreamvm-test-fixtures/fixtures/fib.beam fib:fib/1 37' \
  'fib-after=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/fib.beam fib:fib/1 37' \
  'tail-before=/tmp/dreamvm-before-cont-byte-len run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam jit_tailchain:run/1 100000000' \
  'tail-after=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam jit_tailchain:run/1 100000000' \
  'ring-before=/tmp/dreamvm-before-cont-byte-len run crates/dreamvm-test-fixtures/fixtures/ring.beam ring:run/2 1000 50000' \
  'ring-after=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/ring.beam ring:run/2 1000 50000'
```

Median wall time:

| row | before | after |
| --- | ---: | ---: |
| `rec_mutual:mf/1 36` | 155 ms | 148 ms |
| `fib:fib/1 37` | 207 ms | 205 ms |
| `jit_tailchain:run/1 100000000` | 127 ms | 132 ms |
| `ring:run/2 1000 50000` | 73 ms | 69 ms |

Hardware counters were the cleaner signal on the noisy rows:

| row | cycles before | cycles after | instructions before | instructions after |
| --- | ---: | ---: | ---: | ---: |
| `rec_mutual:mf/1 36` | 676.382M | 685.637M | 3.205991B | 3.199834B |
| `ring:run/2 1000 50000` | 301.698M | 299.223M | 771.324M | 771.318M |
| `jit_tailchain:run/1 100000000` | 594.306M | 592.748M | 2.612429B | 2.607525B |

`gen_server` moved in the right direction on both wall time and counters:

```bash
scripts/perf-ab-interleaved.sh 9 \
  'gen-before=/tmp/dreamvm-before-cont-byte-len run crates/dreamvm-test-fixtures/fixtures/ping_pong_bench.beam ping_pong_bench:run/1 100000 --pa crates/dreamvm-test-fixtures/fixtures --pa crates/dreamvm-test-fixtures/fixtures/otp' \
  'gen-after=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/ping_pong_bench.beam ping_pong_bench:run/1 100000 --pa crates/dreamvm-test-fixtures/fixtures --pa crates/dreamvm-test-fixtures/fixtures/otp'
```

| row | before | after |
| --- | ---: | ---: |
| median wall | 800 ms | 788 ms |
| cycles | 3.900119B | 3.828726B |
| instructions | 10.894059B | 10.893332B |
| branches | 1.966249B | 1.966107B |
| branch misses | 2.836M | 2.750M |

## Status Run

```bash
DREAM_BIN=/home/devuser/projects/dreamvm/target/release/dreamvm \
REPS=11 WARMUP=1 scripts/perf-throughput.sh
```

All covered workloads produced matching results on DREAM and C BEAM.

| workload | D-cmp ms | C-cmp ms | ratio | status |
| --- | ---: | ---: | ---: | --- |
| ring | 4.27 | 1.57 | 2.71x | FAIL |
| sieve | 0.75 | 0.52 | 1.44x | PASS |
| factorial | 230.02 | 633.08 | 0.36x | PASS |
| fib | 71.42 | 51.19 | 1.40x | PASS |
| gen_server | 10.39 | 1.73 | 6.00x | FAIL |
| mutual | 17.78 | 11.15 | 1.59x | FAIL |
| tailchain | 4.48 | 5.45 | 0.82x | PASS |
| callext | 33.92 | 28.04 | 1.21x | PASS |
| callext_bif | 37.95 | 32.27 | 1.18x | PASS |

The remaining FAIL rows are unchanged: `ring`, `gen_server`, and `mutual`.
`ring` is startup-subtraction sensitive in the status-sized row; the longer
focused ring row is the better signal for this change.

## Rejected Adjacent Shape

A typed fused-recursion continuation byte-offset experiment carried the hot
typed continuation length as bytes in SSA, converting to the frame's word count
only on exits. CLIF inspection confirmed that hot push/pop no longer emitted
`len * 8`, but the added cap and exit conversions increased code size and
register pressure.

Focused A/B rejected it:

| row | before | after |
| --- | ---: | ---: |
| `rec_mutual:mf/1 36` median | 146 ms | 153 ms |
| `fib:fib/1 37` median | 209 ms | 218 ms |
| `jit_tailchain:run/1 100000000` median | 132 ms | 141 ms |

Do not re-pick that byte-offset shape without assembly evidence that the extra
conversions and spills are gone.
