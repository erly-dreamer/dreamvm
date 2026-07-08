# JIT static append nil-RHS peephole, 2026-07-08

## Question

After raw user-module `CallExt` hot state landed, the static-BIF append row was
still expensive. `callext_bif_loop:run/2 5M` retired about 3.07B instructions
and 0.647B branches, with profiles dominated by boxed register traffic around
the `erlang:++/2` call.

The hot bytecode shape is:

```text
move Xsrc -> X0
move [] -> X1
call_ext erlang:'++'/2
move X0 -> Xsrc
move Y0 -> X0
```

For this fixture, the append operation is `Acc ++ []`. The result is the left
operand when the left operand is a proper list, and failure must still raise
through the normal interpreter `CallExt` path.

## Change

The JIT now recognizes that exact static append window when the following
instruction immediately restores `X0` from Y state. That extra condition keeps
the peephole from leaving an observable stale temporary in `X0` for unrelated
bytecode shapes.

The generated code:

- Flushes any raw fact for the source X register.
- Charges the skipped BEAM instruction costs.
- Calls a narrow `shim_append_nil_rhs_x` that validates `X[src] ++ []`, charges
  the append walk cost, and leaves `X[src]` unchanged on the usual keep-left
  result.
- Deopts on append failure so the interpreter re-runs the canonical `CallExt`
  path and raises the normal exception.

## Generated Code Check

The current CLIF dump for `callext_bif_loop:run/2` shows the append setup
collapsed into one charged call before the existing `Y0 -> X0` restore. The
old hot sequence no longer emits separate calls for:

- `move Xsrc -> X0`.
- `move [] -> X1`.
- generic static append over `X0` and `X1`.
- `move X0 -> Xsrc`.

Dump command:

```bash
DREAM_JIT_DUMP_DIR=/tmp/dreamvm-callext-bif-dump \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam \
  "callext_bif_loop:run/2" 10 "[0]"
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

Baseline is the previous committed binary after raw user-module `CallExt` hot
state. Current is this patch.

```bash
scripts/perf-ab-interleaved.sh 9 \
  'base_bif=/tmp/dreamvm-append-nil-jit-base run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  'cur_bif=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  'base_ext=/tmp/dreamvm-append-nil-jit-base run crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam "jit_callext_a:run/2" 5000000 0 --pa crates/dreamvm-test-fixtures/fixtures' \
  'cur_ext=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam "jit_callext_a:run/2" 5000000 0 --pa crates/dreamvm-test-fixtures/fixtures'
```

| workload | base min ms | base median ms | current min ms | current median ms | verdict |
| --- | ---: | ---: | ---: | ---: | --- |
| `callext_bif_loop:run/2 5M` | 155 | 169 | 118 | 119 | 1.42x median win |
| `jit_callext_a:run/2 5M` | 56 | 66 | 58 | 61 | control neutral |

Round 0 result checks matched: `[0]` for `callext_bif_loop` and
`12500002500000` for `jit_callext_a`.

## Hardware Counters

`perf stat -r 5 -x , -e cycles,instructions,branches,branch-misses`.

| workload | variant | cycles | instructions | branches | branch misses | elapsed |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `callext_bif` | base | 748,472,814 | 3,071,724,425 | 646,917,007 | 479,364 | 0.1520s |
| `callext_bif` | current | 556,910,546 | 2,451,343,497 | 476,856,086 | 471,108 | 0.1146s |
| `callext` | base | 265,510,562 | 1,019,401,041 | 172,691,402 | 507,173 | 0.0805s |
| `callext` | current | 261,187,703 | 1,019,703,982 | 172,790,224 | 498,235 | 0.0788s |

The target row is a structural win: cycles drop about 26%, retired
instructions about 20%, and branches about 26%. The user-module `CallExt`
control row stays retired-work neutral.

## Conclusion

This was worth keeping because it removes a repeated boxed setup around a
static BIF call without changing exception ownership. It does not solve the
remaining loop-state problem: `callext_bif_loop` still carries the counter and
accumulator through boxed X/Y state around the allocation and tail call. The
next larger static-BIF lever is mixed raw loop state for this shape, with cold
materialization at append failure, yield coherence, and final visibility.
