# JIT static append frame elision, 2026-07-08

## Question

After nil-RHS append validation caching, the `callext_bif_loop` CLIF still had
a local Y frame around the append site:

```text
allocate 1
move X0 -> Y0
... cached Acc ++ [] validation ...
move Y0 -> X0
deallocate 1
call_only run/2
```

That frame existed in the original bytecode because `call_ext erlang:++/2`
clobbers `X0`. Once the cached nil-RHS append lowering no longer clobbers
`X0`, the frame only protects against a clobber that the native path no longer
performs.

## Change

The JIT now recognizes the self-tail append frame:

- `allocate 1`
- `move X0 -> Y0`
- the cacheable `Acc ++ []` append window
- `move Y0 -> X0`
- `deallocate 1`
- self-tail `call_only`

For that exact shape it emits:

- A single aggregate reduction charge for the skipped frame and append-window
  instructions.
- The cached nil-RHS append validation shim.
- The existing self-tail backedge lowering.

The matcher requires the following tail call to be the current self-tail loop
backedge, so this does not elide arbitrary non-tail frames. Append failure still
deopts and the interpreter re-runs from the saved entry state, preserving the
canonical exception path.

## Generated Code Check

The current CLIF dump for `callext_bif_loop:run/2` no longer declares or calls
the allocate, move X-to-Y, move Y-to-X, or deallocate shims in the hot frame
region. The hot append block is now an aggregate `-7` reduction charge followed
by `shim_append_nil_rhs_cached_x`, then the self-tail budget check.

Dump command:

```bash
DREAM_JIT_DUMP_DIR=/tmp/dreamvm-frame-elide-dump \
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

Baseline is the previous committed binary after nil-RHS append validation
caching. Current is this patch.

```bash
scripts/perf-ab-interleaved.sh 9 \
  'base_bif=/tmp/dreamvm-frame-elide-base run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  'cur_bif=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  'base_ext=/tmp/dreamvm-frame-elide-base run crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam "jit_callext_a:run/2" 5000000 0 --pa crates/dreamvm-test-fixtures/fixtures' \
  'cur_ext=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam "jit_callext_a:run/2" 5000000 0 --pa crates/dreamvm-test-fixtures/fixtures'
```

| workload | base min ms | base median ms | current min ms | current median ms | verdict |
| --- | ---: | ---: | ---: | ---: | --- |
| `callext_bif_loop:run/2 5M` | 73 | 77 | 60 | 63 | 1.22x median win |
| `jit_callext_a:run/2 5M` | 57 | 63 | 62 | 64 | control neutral |

Round 0 result checks matched: `[0]` for `callext_bif_loop` and
`12500002500000` for `jit_callext_a`.

## Hardware Counters

`perf stat -r 5 -x , -e cycles,instructions,branches,branch-misses`.

| workload | variant | cycles | instructions | branches | branch misses | elapsed |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `callext_bif` | base | 341,054,112 | 1,534,242,411 | 302,394,130 | 463,751 | 0.0865s |
| `callext_bif` | current | 263,616,892 | 888,577,455 | 197,233,664 | 459,625 | 0.0682s |
| `callext` | base | 265,542,441 | 1,017,757,588 | 172,796,230 | 496,851 | 0.0696s |
| `callext` | current | 264,301,660 | 1,020,712,998 | 172,783,124 | 497,905 | 0.0699s |

The target row is a structural win: cycles drop about 23%, retired
instructions about 42%, and branches about 35%. The control row stays
retired-work neutral.

## Fresh Profile

After frame elision, `callext_bif_loop:run/2 20M` is short enough that scheduler
and result clone/drop noise are prominent. The useful signal is that the
allocate, move X-to-Y, move Y-to-X, and deallocate shims are gone from the hot
rows.

Top non-child symbols:

| symbol | samples |
| --- | ---: |
| generated `jit_run_2_0` | 28.87% |
| scheduler `run_one` | 19.94% |
| `Term::drop` | 16.95% |
| `Term::clone` | 7.51% |
| `shim_append_nil_rhs_cached_x` | 4.41% |
| `execute_jit` | 3.04% |
| `shim_is_integer` | 1.08% |

## Conclusion

This is worth keeping. It removes the local protection frame that became
unnecessary once the native append path stopped clobbering `X0`.

The remaining static-BIF row is mostly generated loop code, scheduler seam,
result clone/drop visibility, and the cached append shim itself. Another
isolated append tweak is unlikely to move as much as a broader loop-state or
native-entry seam change.
