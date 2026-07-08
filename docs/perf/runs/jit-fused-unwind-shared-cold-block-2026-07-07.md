# JIT fused unwind shared cold block - 2026-07-07

## Summary

Fused non-tail recursion now routes per-site unwind edges through one shared
cold spill/drain block. Each miss site still carries its exact `resume_ip` and
live Y length, but the generated site body now only materializes those constants
and jumps to the shared block. The shared block calls `shim_spill_frame` once
and then drains the fused continuation stack.

This preserves the existing unwind semantics and reduces generated cold-path
duplication. It is a code-layout and code-size improvement, not a new hot-path
data representation.

## Commands

```bash
cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run
cargo build --release -p dreamvm-cli --features unsafe-jit

DREAM_JIT_DUMP_DIR=/tmp/dreamvm-shared-unwind-fib-dump \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam 'fib:fib/1' 37

DREAM_JIT_DUMP_DIR=/tmp/dreamvm-shared-unwind-mutual-dump \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam 'rec_mutual:mf/1' 36

hyperfine --warmup 2 --runs 10 \
  'target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/fib.beam "fib:fib/1" 37' \
  'target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam "rec_mutual:mf/1" 36' \
  'target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam "jit_tailchain:run/1" 100000000'

perf stat -x, -r 5 \
  -e task-clock:u,cycles:u,instructions:u,branches:u,branch-misses:u \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/fib.beam 'fib:fib/1' 37
```

The same `perf stat` shape was used for `rec_mutual` and `jit_tailchain`.

## Dump Shape

Compared against the immediate Y-frame run:

```text
fib CLIF bytes        44684 -> 17494
fib CLIF lines         1769 -> 714
fib external calls       82 -> 13
fib brif               121 -> 52
fib return sites        53 -> 7

mutual CLIF bytes    122794 -> 35062
mutual CLIF lines      4686 -> 1399
mutual external calls   260 -> 25
mutual brif             341 -> 106
mutual return sites     102 -> 8
```

The dumped binary mapping for `fib` stays one 4KB page. The `rec_mutual` shared
body drops from a 12KB mapping to one 4KB page, and the public wrappers drop to
tiny entries.

## Timings

Compared against the immediate Y-frame run:

```text
fib:fib/1 37                  930.3 ms -> 915.0 ms
rec_mutual:mf/1 36            546.2 ms -> 556.4 ms
jit_tailchain:run/1 100000000 397.2 ms -> 388.4 ms
```

The wall-time row is modest and partly noisy. `fib` moved in the right direction,
`rec_mutual` stayed inside the prior run's spread, and `tailchain` is neutral as
expected.

## Hardware Counters

Compared against the immediate Y-frame run:

```text
fib task-clock       938.66 ms -> 927.55 ms
fib cycles           4.6600B -> 4.5931B
fib instructions    19.3313B -> 19.3197B
fib branches         3.6430B -> 3.6411B
fib branch-misses    7.4825M -> 7.4448M

mutual task-clock    567.08 ms -> 568.62 ms
mutual cycles        2.7709B -> 2.7391B
mutual instructions 11.6543B -> 11.6823B
mutual branches      2.1765B -> 2.1703B
mutual branch-misses 4.8844M -> 4.8973M

tail task-clock      407.16 ms -> 396.52 ms
tail cycles          1.9575B -> 1.9469B
tail instructions   10.1276B -> 10.1279B
tail branches        1.6985B -> 1.6986B
tail branch-misses   1.1255M -> 1.1516M
```

The counter signal says this is worth keeping: code size drops heavily, cycles
drop slightly on the affected rows, and unaffected tailchain stays neutral.
Instruction count does not fall much because these are cold paths; the benefit
is mostly layout, I-cache footprint, and fewer cold call/return blocks in the
generated body.

## Interpretation

The shared cold block removes the duplicated unwind/drain loop that made the
fused recursion body look much larger than the hot path really is. It also
creates a cleaner landing point for a future typed continuation-payload stack:
payload reboxing now has one cold path to implement instead of many duplicated
site-local paths.

The next higher-impact lever is likely the hot success path itself: repeated
reduction charges, repeated fixnum guard/store sequences, and `shim_is_integer`
guard calls that remain visible after the Y-frame and unwind layout work.
