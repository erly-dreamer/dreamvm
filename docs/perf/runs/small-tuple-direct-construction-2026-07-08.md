# Small Tuple Direct Construction, 2026-07-08

## Question

The fresh `ping_pong_bench:run/1 100000` profile still showed process-row
data movement after the runtime-BIF dispatch guard:

| Symbol | Self |
| --- | ---: |
| `Term::clone` | 6.49% |
| clone under `dispatch::data::put_tuple` | 2.63% |
| clone under `get_tuple_element` | 1.29% |
| boxed-term drop rows | 3.14% |

The process workloads build many small tuples for messages, monitor replies,
and gen-server protocol terms. DREAM's interpreted `put_tuple` built a
temporary `Vec<Term>` for every arity, then `Term::tuple` converted that Vec
into the inline `SmallVec<[Term; 4]>` tuple representation.

Can the hot small tuple arities construct the final tuple payload directly?

## OTP Comparison

OTP's modern tuple construction instruction is `put_tuple2`
(`~/github/erlang/otp/erts/emulator/beam/emu/ops.tab`), used by code compiled
with OTP 22 and later. The interpreter implementation in
`emu/instrs.tab` writes the arity word and each operand directly to `HTOP`,
then stores the resulting tuple pointer in the destination register.

BeamAsm follows the same shape in
`erts/emulator/beam/jit/x86/instr_common.cpp::emit_put_tuple2`: it stores the
arity word and tuple elements directly into the heap payload, including paired
element moves when the source operands are adjacent.

The matching DREAM shape is to build the common inline tuple payload directly,
not route through a temporary growable Vec.

## Change

- Add `Term::tuple4`, matching the existing direct `tuple2` and `tuple3`
  constructors.
- Route interpreted `put_tuple` arities 2, 3, and 4 through the direct
  constructors.
- Route the JIT `shim_put_tuple` arities 2, 3, and 4 through the same direct
  constructors.
- Leave arity 0, arity 1, and arities above 4 on the existing `Vec` path.

The operand evaluation order is unchanged.

## Wall Time

Interleaved release A/B against `/tmp/dreamvm-before-small-tuple-direct`.
Current is `target/release/dreamvm`.

| Row | Build | Min | Median |
| --- | --- | ---: | ---: |
| `ping_pong_bench:run/1 100000` | before | 781 ms | 790 ms |
| `ping_pong_bench:run/1 100000` | current | 768 ms | 780 ms |
| `ring:run/2 1000 50000` | before | 67 ms | 76 ms |
| `ring:run/2 1000 50000` | current | 67 ms | 69 ms |

## Hardware Counters

`perf stat -x, -r 7 -e cycles,instructions,branches,branch-misses`.

| Row | Build | Cycles | Instructions | Branches | Branch misses | CSV time |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `ping_pong_bench:run/1 100000` | before | 3.8461B | 11.2934B | 1.9579B | 2.197M | 816.60 ms |
| `ping_pong_bench:run/1 100000` | current | 3.7757B | 11.1803B | 1.9339B | 2.098M | 765.68 ms |
| `ring:run/2 1000 50000` | before | 316.171M | 812.211M | 138.295M | 443.2K | 75.45 ms |
| `ring:run/2 1000 50000` | current | 307.250M | 803.827M | 136.493M | 445.2K | 84.19 ms |
| `rec_mutual:mf/1 40` | before | 4.3851B | 21.4836B | 4.0335B | 10.179M | 878.21 ms |
| `rec_mutual:mf/1 40` | current | 4.3568B | 21.4788B | 4.0318B | 10.652M | 889.93 ms |

The process rows move coherently on cycles, retired instructions, and
branches. `rec_mutual` is a control: cycles are slightly lower, instructions
are flat, and branch misses are noisy.

## Profile Check

Fresh `ping_pong_bench:run/1 100000` after the change:

| Symbol | Self |
| --- | ---: |
| `Term::clone` | 5.12% |
| clone under `dispatch::data::put_tuple` | 1.09% |
| boxed-term drop rows | 2.17% |

The tuple-construction clone pressure fell in the expected place. Remaining
process-row work is still real: interpreter `run_slot`, scheduler
continuation, tuple extraction, receive scanning, demonitor, message copy, and
boxed-term clone/drop.

## Decision

Keep.

This is not enough to close `gen_server` or `ring`, but it removes real
temporary allocation and clone/drop work from the path that both profiles
still exercise. It also aligns DREAM's tuple construction shape more closely
with OTP's direct heap-fill instruction.

## Validation

- `cargo fmt --check --all`
- `cargo check -p dreamvm-term -p dreamvm-interp -p dreamvm-jit-cranelift --features unsafe-jit`
- `RUSTFLAGS='-Cforce-frame-pointers=yes' cargo build --release -p dreamvm-cli`
- `cargo test -p dreamvm-term tuple4_matches_general_tuple_constructor`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence put_tuple_equivalence`
