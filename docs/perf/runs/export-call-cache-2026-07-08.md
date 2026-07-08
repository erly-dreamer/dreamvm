# Export Call-Site Cache, 2026-07-08

## Question

After internal FxHash indexes and borrowed process-BIF args, the focused
`gen_server` profile still showed repeated user-module export resolution:

- `DreamModule::resolve_exported_function`
- residual hashing under cross-module `CallExt`

OTP routes external calls through export entries. Can DREAM cache the resolved
export target at each static external callsite while preserving hot-code reload
and purge semantics?

## Change

- Added a per-instruction export-call cache to `DreamModule`.
- Cache entries validate the VM-global code-load epoch and the module-table
  snapshot identity before use.
- Cache entries hold the target module through `Weak<DreamModule>`, so stale
  callsites do not keep purged code alive.
- The non-tail and tail `CallExt` user-module fallbacks consume the cache only
  after the ordered intercept, static BIF, process-BIF, HO-table, and ETS chain
  has returned `FallThrough`.

Dynamic `apply` and external-fun dispatch still use the shared MFA funnel and
the existing per-module export index.

## Focused A/B

Baseline was the release binary saved immediately before this change. Current
was the edited release binary.

```bash
scripts/perf-ab-interleaved.sh 7 \
  "base-gen=/home/devuser/dreamvm-perf-baselines/export-cache/dreamvm-before run crates/dreamvm-test-fixtures/fixtures/ping_pong_bench.beam 'ping_pong_bench:run/1' 100000 --pa crates/dreamvm-test-fixtures/fixtures --pa crates/dreamvm-test-fixtures/fixtures/otp" \
  "cache-gen=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/ping_pong_bench.beam 'ping_pong_bench:run/1' 100000 --pa crates/dreamvm-test-fixtures/fixtures --pa crates/dreamvm-test-fixtures/fixtures/otp" \
  "base-callext=/home/devuser/dreamvm-perf-baselines/export-cache/dreamvm-before run crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam 'jit_callext_a:run/2' 5000000 0 --pa crates/dreamvm-test-fixtures/fixtures" \
  "cache-callext=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_callext_a.beam 'jit_callext_a:run/2' 5000000 0 --pa crates/dreamvm-test-fixtures/fixtures" \
  "base-mutual=/home/devuser/dreamvm-perf-baselines/export-cache/dreamvm-before run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam 'rec_mutual:mf/1' 36" \
  "cache-mutual=target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam 'rec_mutual:mf/1' 36"
```

| workload | baseline median | current median | result |
| --- | ---: | ---: | --- |
| `ping_pong_bench:run/1 100000` | 797 ms | 791 ms | -0.8% |
| `jit_callext_a:run/2 5000000 0` | 53 ms | 53 ms | neutral |
| `rec_mutual:mf/1 36` | 142 ms | 143 ms | neutral |

## Hardware Counters

`perf stat -x, -r 5` on `ping_pong_bench:run/1 100000`:

| counter | baseline | current | delta |
| --- | ---: | ---: | ---: |
| cycles:u | 3.915798B | 3.888103B | -0.7% |
| instructions:u | 11.206863B | 11.038259B | -1.5% |
| branches:u | 1.995650B | 1.984183B | -0.6% |
| branch-misses:u | 2.762M | 2.271M | -17.8% |

The wall-time movement is small, but instructions and branch misses moved in
the intended direction on the busy box.

## Interpretation

Keep the change. It is OTP-shaped, code-reload-safe, does not pin old code, and
removes work from the remaining `gen_server` export-resolution row without
hurting the `callext` or recursion controls.

This does not finish the `gen_server` row. The remaining cost is still spread
across dispatch loop work, term clone/drop, monitor/demonitor work, receive, and
scheduler slot overhead.

## Validation

- `cargo check -p dreamvm-ir`
- `cargo check -p dreamvm-ir -p dreamvm-interp`
- `cargo test -p dreamvm-ir export_call_cache --lib`
- `cargo test -p dreamvm-ir exported_resolution_is_canonical_not_packed --lib`
- `cargo test -p dreamvm-interp call_ext --lib`
- `cargo test -p dreamvm-sched code_loading_pipeline --test code_loading_pipeline`
- `cargo test -p dreamvm --test jit_reload_invalidation`
- `cargo build --release -p dreamvm-cli`
- focused interleaved A/B above
- `perf stat -x, -r 5` counters above
