# JIT store-int fast path A/B, 2026-07-07

## Summary

Fresh release profiling on the current JIT compute residuals showed
`jit_tailchain:run/1` dominated by the integer store shim and the generic
`Term::drop` path under that shim.

The JIT store-int shim now skips `Term::drop` only for the no-ownership case:
the old X slot is a fixnum and the new integer result is still in the fixnum
range. Heap occupants and bignum promotions continue through the existing
drop-safe assignment path.

v0.8 conflict check: clear. The change is JIT-internal, uses the existing
`Term` `#[repr(transparent)]` contract and public fixnum constants already used
by Tier 2 loads, does not freeze new public term layout, and does not touch
`#[bif]`, `ProcessBifCtx`, `BifReturn`, or apply surfaces.

## Profile

Command:

```bash
perf record -F 999 -e task-clock:u -g \
  -o /tmp/dreamvm-perf-jit-tailchain.data \
  -- /home/devuser/dream-dreamvm-perf-jit-disk/release/dreamvm \
  run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 100000000
```

Before:

- captured samples: 1488
- task-clock event count: 1.489s
- top flat symbols:
  - `shim_store_int`: 32.93%
  - generated `jit_ping_2_0`: 20.16%
  - `Term::drop`: 18.62%
  - generated `jit_pong_2_1`: 16.60%

After:

- captured samples: 1197
- task-clock event count: 1.198s
- top flat symbols:
  - `shim_store_int`: 33.33%
  - generated `jit_ping_2_0`: 25.31%
  - generated `jit_pong_2_1`: 24.39%
  - scheduler `run_one`: 4.76%

`Term::drop` disappeared from the hot flat profile. `shim_store_int` remains the
top symbol, now representing the remaining store, range check, and tag work.

## Focused A/B

Tailchain, amplified profile workload:

```bash
scripts/perf-ab-interleaved.sh 9 \
  'base=/tmp/dreamvm-jit-store-base run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam "jit_tailchain:run/1" 100000000' \
  'fast=/tmp/dreamvm-jit-store-fast run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam "jit_tailchain:run/1" 100000000'
```

| variant | min ms | median ms |
|---|---:|---:|
| base | 1482 | 1539 |
| fast | 1196 | 1210 |

Fib throughput row shape:

```bash
scripts/perf-ab-interleaved.sh 9 \
  'base=/tmp/dreamvm-jit-store-base run crates/dreamvm-test-fixtures/fixtures/fib.beam "fib:fib/1" 35' \
  'fast=/tmp/dreamvm-jit-store-fast run crates/dreamvm-test-fixtures/fixtures/fib.beam "fib:fib/1" 35'
```

| variant | min ms | median ms |
|---|---:|---:|
| base | 571 | 583 |
| fast | 513 | 526 |

Mutual recursion throughput row shape:

```bash
scripts/perf-ab-interleaved.sh 9 \
  'base=/tmp/dreamvm-jit-store-base run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam "rec_mutual:mf/1" 32' \
  'fast=/tmp/dreamvm-jit-store-fast run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam "rec_mutual:mf/1" 32'
```

| variant | min ms | median ms |
|---|---:|---:|
| base | 146 | 149 |
| fast | 139 | 144 |

All round-zero outputs matched between base and fast:

- tailchain: `100000000`
- fib: `9227465`
- mutual: `2178309`

## Tests

Focused validation:

```bash
cargo fmt --all --check
cargo test -p dreamvm-jit-cranelift --features unsafe-jit
```

Full validation before commit:

```bash
cargo fmt --all --check
cargo check -p dreamvm-jit-cranelift --features unsafe-jit
cargo test -p dreamvm-jit-cranelift --features unsafe-jit
cargo bench -p dreamvm --features unsafe-jit --bench jit_call_paths -- 'jit_recursion|jit_tailchain' --sample-size 10 --warm-up-time 1 --measurement-time 3
just gate
```
