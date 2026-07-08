# JIT raw CallExt hot state, 2026-07-08

## Question

After immediate move-shim cleanup, the user-module `CallExt` row still spent
time in generated caller/callee bodies, integer guards, move shims, clone/drop,
and the epoch guard. The next question was whether a simple cross-module callee
such as `jit_callext_b:add/2` should be executed as typed raw state inside the
caller loop instead of as a native call over boxed X/Y frame state.

## Change

Compiled cross-module targets now carry an internal raw-fixnum summary for
simple leaf callees:

- `Label` / `Line` / `TestHeap` metadata.
- Integer guards.
- One `Bif2` or `GcBif2` `+`, `-`, or `*` over X-register operands.
- X-register destination.
- `Return`.

An admitted caller can use that summary at a non-tail `CallExt` site:

- Check the code-load epoch as before.
- Charge the callee's successful instruction cost.
- Run the callee arithmetic directly over raw lattice values.
- Rebox only on guard miss, overflow, code reload, yield coherence, or final
  external visibility.

The caller loop also now carries raw X values through supported branch labels
inside self-tail lattice loops. That keeps the base-case fail edge from losing
the loop-header PHI values before the hot non-base path. `is_integer` over an
already-known raw fixnum is a no-op. The existing inline one-slot Y-frame helpers
are enabled for this raw self-tail mode, and the inline X-to-Y save records the
raw Y payload so the later Y-to-X restore does not fall back to a move shim.

## Generated Code Check

The current CLIF dump for `jit_callext_a:run/2` shows the intended shape:

- The base-case false edge branches to `block4(v5, v6)`, carrying raw X0/X1.
- The cross-module add is `iadd.i64 v4, v3`; there is no native call to
  `jit_callext_b:add/2` in the hot path.
- The old scratch swap sequence using X1021 (`1019`) is gone.
- The Y restore no longer emits `move_y_x`; deallocate is inline with only a
  cold slow call if the popped Y slot is not immediate.

Dump command:

```bash
DREAM_JIT_DUMP_DIR=/tmp/dreamvm-raw-callext-dump \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam \
  "jit_callext_a:run/2" 10 0 \
  --pa crates/dreamvm-test-fixtures/fixtures
```

## Validation

```bash
cargo fmt --all
cargo test -p dreamvm-jit-cranelift --features unsafe-jit
cargo build --release -p dreamvm-cli
```

The release build still reports the existing unrelated `dreamvm-term`
`arena_kernel.rs` unused-variable warning.

## Interleaved Timing

Baseline is the previous committed binary after immediate move-shim cleanup.
Current is this patch.

```bash
scripts/perf-ab-interleaved.sh 9 \
  'base_ext=/tmp/dreamvm-raw-callext-base run crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam "jit_callext_a:run/2" 5000000 0 --pa crates/dreamvm-test-fixtures/fixtures' \
  'cur_ext=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam "jit_callext_a:run/2" 5000000 0 --pa crates/dreamvm-test-fixtures/fixtures' \
  'base_bif=/tmp/dreamvm-raw-callext-base run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  'cur_bif=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"'
```

| workload | base min ms | base median ms | current min ms | current median ms | verdict |
| --- | ---: | ---: | ---: | ---: | --- |
| `jit_callext_a:run/2 5M` | 123 | 129 | 60 | 65 | 1.98x median win |
| `callext_bif_loop:run/2 5M` | 154 | 162 | 154 | 157 | neutral positive |

Round 0 result checks matched: `12500002500000` for `callext` and `[0]` for
`callext_bif`.

## Hardware Counters

`perf stat -r 5 -e cycles,instructions,branches,branch-misses`.

| workload | variant | cycles | instructions | branches | branch misses | elapsed |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `callext` | base | 603,445,125 | 2,771,130,410 | 567,151,510 | 485,262 | 0.1333s |
| `callext` | current | 262,582,605 | 1,020,487,469 | 172,740,155 | 497,983 | 0.0828s |
| `callext_bif` | base | 755,917,408 | 3,071,845,080 | 646,926,235 | 479,667 | 0.1696s |
| `callext_bif` | current | 749,085,819 | 3,071,835,024 | 646,931,398 | 474,701 | 0.1751s |

The target row is a structural win: cycles drop about 56%, retired
instructions about 63%, and branches about 70%. The static-BIF control row is
retired-work neutral and slightly lower on cycles.

## Conclusion

This is the right `CallExt` direction. Simple fixnum user-module callees should
stay in typed raw hot state inside admitted loops, with boxed frame state only
at external visibility and cold miss boundaries.

Remaining visible work is no longer the native callee call or swap/restore
shims. The hot row is now generated loop code, epoch checking, reduction
accounting, and mandatory backedge X-store/yield coherence.
