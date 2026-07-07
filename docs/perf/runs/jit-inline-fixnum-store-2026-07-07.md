# JIT inline fixnum store, 2026-07-07

## Summary

The post-W25 `tailchain` profile put `shim_store_int` at the top of the
remaining native tail-cycle cost. The shim already had a drop-safe fast path for
the no-ownership case, where an in-range fixnum overwrites an existing fixnum,
but every Tier-2 arithmetic result still crossed the Rust shim boundary to take
that path.

The JIT now emits that common store inline. It checks that the raw integer
result fits the fixnum range and that the destination slot currently holds a
fixnum, then writes the tagged word directly. If either check fails, codegen
branches to the existing `shim_store_int`, so bignum promotion and heap-slot
replacement keep the same drop-safe behavior as before. Lattice flushes use the
same helper, so self-tail loop backedges also get the inline path when possible.

## Profile

Command:

```bash
perf record -e task-clock:u -F 999 --call-graph fp \
  -o /tmp/dreamvm-tailchain-w25.data -- \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam \
  'jit_tailchain:run/1' 300000000
```

Baseline top symbols:

| self | symbol |
|-----:|--------|
| 33.50% | `dreamvm_jit_cranelift::shims::shims_impl::shim_store_int` |
| 26.99% | `jit_ping_2_0` |
| 24.12% | `jit_pong_2_1` |

After the change, `shim_store_int` drops out of the visible top profile and the
compiled tail-cycle bodies dominate:

| self | symbol |
|-----:|--------|
| 41.37% | `jit_pong_2_1` |
| 38.14% | `jit_ping_2_0` |
| 4.87% | `dreamvm_sched::run_loop::<impl dreamvm_sched::Scheduler>::run_one` |

## Focused A/B

Both binaries were release builds with `RUSTFLAGS='-Cforce-frame-pointers=yes'`
so the profile and A/B used the same codegen mode. Baseline was copied before
the source edit; `inline-store` was rebuilt after the final code change.

Command:

```bash
hyperfine --warmup 2 --runs 12 \
  --command-name base \
  '/tmp/dreamvm-inline-store-base run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam "jit_tailchain:run/1" 100000000' \
  --command-name inline-store \
  '/tmp/dreamvm-inline-store-fast run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam "jit_tailchain:run/1" 100000000'
```

Result:

| binary | mean | sigma |
|--------|-----:|------:|
| base | 1.215 s | 0.013 s |
| inline-store | 982.6 ms | 10.7 ms |

`inline-store` ran 1.24x +/- 0.02 faster.

Adjacent smokes:

| workload | base | inline-store | result |
|----------|-----:|-------------:|--------|
| `fib:fib/1 35` | 535.8 ms | 494.6 ms | 1.08x +/- 0.04 |
| `rec_mutual:mf/1 32` | 145.9 ms | 137.3 ms | 1.06x +/- 0.10 |
| `sieve:run/1 2000` | 27.6 ms | 24.5 ms | noisy positive |
| `ring:run/2 1000 50000` | 250.4 ms | 249.6 ms | neutral |
| `callext_bif_loop:run/2 5000000 [0]` | 184.0 ms | 177.3 ms | neutral positive |
| `lattice_loop:run/2 100000 0` | 19.0 ms | 17.5 ms | noisy positive |

## Throughput Oracle

Command:

```bash
cargo build --release -p dreamvm-cli
DREAM_BIN=/tmp/dreamvm-inline-store-fast-normal REPS=5 WARMUP=1 \
  scripts/perf-throughput.sh
```

The normal release throughput oracle matched OTP 29.0.1 on every covered
workload. The target row reported `tailchain` at 10.04x in this run; the
focused A/B above is the performance signal because the full oracle's small OTP
compute timings vary enough to move individual ratios between runs.

## Validation

- `cargo fmt --all --check`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test compile_and_run`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test equivalence`
- `cargo test -p dreamvm-jit-cranelift --features unsafe-jit --test reduction_accounting`
