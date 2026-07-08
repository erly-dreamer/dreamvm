# JIT static append nil-RHS validation cache, 2026-07-08

## Question

After the static append nil-RHS peephole, `callext_bif_loop:run/2` still spent
most of its time validating `Acc ++ []`. The setup around the call was gone,
but the append helper still walked the unchanged left operand every iteration
to validate that it was a proper list and to compute the append reduction cost.

Since BEAM terms are immutable and this loop leaves the accumulator unchanged,
the next question was whether the JIT can validate the nil-RHS append once per
native frame and reuse the raw append cost on later iterations.

## Change

The JIT frame now carries a tiny nil-RHS append cache:

- Source X register.
- Raw `Term` word that was validated.
- Raw append reduction cost.
- Valid flag.

The compiler emits the cached shim only when a static scan proves the source X
register has no writes outside the skipped append window. The current
`callext_bif_loop` shape qualifies because the only source-register clobber is
inside the `move Xsrc -> X0`, `move [] -> X1`, `call_ext erlang:++/2`,
`move X0 -> Xsrc` window that the peephole skips.

The cached shim:

- Validates `X[src] ++ []` on the first miss.
- Records the source raw word and raw append cost for a keep-left result.
- Charges the cached raw append cost on later hits without walking the list.
- Invalidates and writes through for the defensive value-result case.
- Deopts on failure so the interpreter owns the canonical exception path.

## Validation

```bash
cargo fmt --all
cargo test -p dreamvm-jit-cranelift --features unsafe-jit
cargo build --release -p dreamvm-cli
```

The release build still reports the existing unrelated `dreamvm-term`
`arena_kernel.rs` unused-variable warning.

## Interleaved Timing

Baseline is the previous committed binary after the static append nil-RHS
peephole. Current is this patch.

```bash
scripts/perf-ab-interleaved.sh 9 \
  'base_bif=/tmp/dreamvm-append-cache-base run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  'cur_bif=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  'base_ext=/tmp/dreamvm-append-cache-base run crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam "jit_callext_a:run/2" 5000000 0 --pa crates/dreamvm-test-fixtures/fixtures' \
  'cur_ext=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam "jit_callext_a:run/2" 5000000 0 --pa crates/dreamvm-test-fixtures/fixtures'
```

| workload | base min ms | base median ms | current min ms | current median ms | verdict |
| --- | ---: | ---: | ---: | ---: | --- |
| `callext_bif_loop:run/2 5M` | 120 | 131 | 78 | 82 | 1.60x median win |
| `jit_callext_a:run/2 5M` | 60 | 68 | 63 | 67 | control neutral |

Round 0 result checks matched: `[0]` for `callext_bif_loop` and
`12500002500000` for `jit_callext_a`.

## Hardware Counters

`perf stat -r 5 -x , -e cycles,instructions,branches,branch-misses`.

| workload | variant | cycles | instructions | branches | branch misses | elapsed |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `callext_bif` | base | 568,775,023 | 2,451,307,605 | 476,840,828 | 481,851 | 0.1161s |
| `callext_bif` | current | 342,091,956 | 1,534,263,635 | 302,402,344 | 469,352 | 0.0838s |
| `callext` | base | 297,042,763 | 1,022,505,685 | 172,733,406 | 500,300 | 0.0562s |
| `callext` | current | 265,448,800 | 1,016,487,379 | 172,715,657 | 494,155 | 0.0561s |

The target row is a structural win: cycles drop about 40%, retired
instructions about 37%, and branches about 37%. The control row stays neutral
on retired work; the baseline control cycles had visible host noise.

## Fresh Profile

After the cache, the append walk is no longer in the top rows for
`callext_bif_loop:run/2 20M`.

Top non-child symbols:

| symbol | samples |
| --- | ---: |
| generated `jit_run_2_0` | 51.65% |
| scheduler `run_one` | 12.02% |
| `shim_deallocate` | 5.48% |
| `shim_move_y_x` | 4.37% |
| `Term::clone` | 3.07% |
| `shim_move_x_y` | 0.88% |
| `shim_append_nil_rhs_cached_x` | 0.88% |

## Conclusion

This is worth keeping. It removes the repeated proper-list walk and reduction
cost computation for a source-invariant `Acc ++ []` loop while preserving the
first-iteration validation and the canonical deopt-on-failure path.

The next static-BIF row is no longer append dispatch. It is generated loop code,
scheduler boundary work, and the remaining boxed Y-frame movement around the
counter save/restore.
