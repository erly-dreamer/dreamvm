# JIT list filter rem loop, 2026-07-08

## Question

Can the `sieve` FAIL row move if DREAM stops interpreting the compiler-generated
list-comprehension helper for:

```erlang
[X || X <- Rest, X rem P =/= 0]
```

The previous standalone list/rem attempt was negative because it only lowered
isolated opcodes. The new probe admits the whole private helper shape and keeps
all non-fast cases on the interpreter fallback.

## OTP comparison

OTP BeamAsm treats the same ingredients as native instruction work:

- `erts/emulator/beam/jit/x86/ops.tab` fuses `is_nonempty_list` followed by
  `get_list`.
- `erts/emulator/beam/jit/x86/ops.tab` lowers `put_list` into cons-building
  instructions.
- `erts/emulator/beam/jit/x86/ops.tab` maps `gc_bif2 erlang:rem/2` to
  `i_rem`, and `instr_arith.cpp` has a small-integer native path with generic
  fallback for divisor zero, non-small operands, and overflow edges.

The DREAM change follows that direction at a coarser granularity: one native
helper for the exact list-filter loop, with deopt back to the interpreter for
everything outside the admitted fixnum proper-list shape.

## Change

`dreamvm-jit-cranelift` now recognizes the private helper IR shape:

- `is_nonempty_list X0`
- `get_list X0, X2, X0`
- `gc_bif2 erlang:rem/2 X2, X1 -> X3`
- `is_ne_exact X3, 0`
- recursive keep and skip arms rebuilding the filtered list
- nil return arm and existing bad-generator fallback arm

The custom native body calls `shim_filter_rem_ne_zero`.

The shim:

- reads `X0` as the source list and `X1` as the divisor
- admits only proper lists whose heads and divisor are immediate integers
- deopts on divisor zero, bignum or heap heads, improper lists, internal rem
  overflow, or a list above the native cell cap
- computes the exact reduction charge from packed costs derived from the
  admitted IR
- builds the output list only after the full scan succeeds
- writes the result to `X0` and returns `JITFRAME_OK`

## Focused A/B

Baseline binary:
`/tmp/dreamvm-before-sieve-filter`

Candidate binary:
`/home/devuser/projects/dreamvm/target/release/dreamvm`

Wall time, interleaved:

| Row | Base min | New min | Base median | New median |
| --- | ---: | ---: | ---: | ---: |
| `sieve:run/1 2000`, 31 reps | 22 ms | 19 ms | 30 ms | 26 ms |
| `sieve:run/1 8000`, 11 reps | 68 ms | 32 ms | 73 ms | 37 ms |

Hardware counters, `perf stat -r 5 -e cycles,instructions,branches,branch-misses`:

| Row | Metric | Base | New |
| --- | --- | ---: | ---: |
| `sieve:run/1 2000` | cycles | 76.002M | 62.001M |
| `sieve:run/1 2000` | instructions | 231.414M | 140.767M |
| `sieve:run/1 2000` | branches | 44.225M | 26.359M |
| `sieve:run/1 2000` | branch misses | 406.9K | 414.6K |
| `sieve:run/1 8000` | cycles | 314.892M | 128.069M |
| `sieve:run/1 8000` | instructions | 1.457848B | 393.725M |
| `sieve:run/1 8000` | branches | 282.714M | 76.105M |
| `sieve:run/1 8000` | branch misses | 456.8K | 466.8K |

The status-sized row is startup-sensitive in wall time, but counters show real
work removal. The larger row exposes the full effect.

## Full Status Run

`DREAM_BIN=/home/devuser/projects/dreamvm/target/release/dreamvm REPS=11 WARMUP=1 scripts/perf-throughput.sh`

`DREAM floor: 20.77 ms`

| Workload | D-cmp ms | C-cmp ms | ratio | status |
| --- | ---: | ---: | ---: | --- |
| ring | 2.55 | 1.68 | 1.52x | FAIL |
| sieve | 0.68 | 0.48 | 1.42x | PASS |
| factorial | 227.06 | 619.30 | 0.37x | PASS |
| fib | 72.84 | 52.10 | 1.40x | PASS |
| gen_server | 11.93 | 2.36 | 5.05x | FAIL |
| mutual | 17.43 | 11.09 | 1.57x | FAIL |
| tailchain | 2.57 | 5.37 | 0.48x | PASS |
| callext | 31.32 | 28.24 | 1.11x | PASS |
| callext_bif | 34.40 | 32.72 | 1.05x | PASS |

All rows produced matching DREAM and C BEAM results.

## Decision

Keep the change.

`sieve` moved from FAIL to PASS in the full status run. The remaining FAIL rows
are now `ring`, `gen_server`, and `mutual`, with `ring` barely above the bar in
this run.
