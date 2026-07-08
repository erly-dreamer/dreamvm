# Process BIF Call-Site Hints, 2026-07-08

## Question

After the post-dispatch scheduler slot join, `gen_server` profiles still showed
hot dispatch-chain lookup work:

- `BifTable::lookup` around 2.45%.
- `SipHasher` rows around 7% combined.
- `ProcessBifTable::lookup` and HO-table lookups smaller but repeated.

Can direct `call_ext` sites cache process-BIF dispatch slots, and can the HO
fallback chain avoid probing unrelated module tables?

## Change

- Added `BifResolver::resolve_process_bif_index`.
- Lowered each `ExtFunc` with a separate `process_bif_index`, distinct from the
  static `bif_ref`.
- Built `ProcessBifTable` from `PROCESS_BIF_REGISTRY`, the same ordered view the
  resolver uses, so cached process-BIF indices are dispatch slots.
- In `dispatch_resolved_mfa`, direct process-BIF call sites now skip the static
  BIF miss probe and the process-BIF MFA lookup after intercept precedence is
  preserved.
- Added module gates before the lists, maps, and ssl HO-table lookups.

This keeps static BIF dispatch separate from process-BIF dispatch. Process BIFs
still run through `ProcessBifCtx` with the live caller PID and `ProcessTable`.

## Commands

Release build:

```bash
cargo build --release -p dreamvm-cli
```

Focused interleaved A/B:

```bash
target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/ping_pong_bench.beam \
  'ping_pong_bench:run/1' 100000 \
  --pa crates/dreamvm-test-fixtures/fixtures \
  --pa crates/dreamvm-test-fixtures/fixtures/otp
```

The baseline binary was a detached worktree at
`feat(dreamvm-sched): join post-dispatch slot state`. Current was this change.

Integrated status:

```bash
DREAM_BIN=target/release/dreamvm REPS=11 WARMUP=1 scripts/perf-throughput.sh
```

## Focused A/B

| workload | baseline median | current median | delta |
| --- | ---: | ---: | ---: |
| `ping_pong_bench:run/1 100000` | 932.482 ms | 836.020 ms | -10.3% |
| `callext_bif_loop:run/2 5000000` | 49.825 ms | 52.378 ms | noisy control |

The process-BIF hint alone produced a smaller focused movement before the HO
gates were added: `gen_server(100000)` 929.940 ms -> 913.559 ms, about -1.8%.
The HO gates removed the remaining repeated unrelated-table probes in the same
dispatch funnel.

## Profile Check

Post-change `gen_server(100000)` flat profile:

| row | sample share |
| --- | ---: |
| `Dispatcher<P>::run_slot` | 13.22% |
| `run_one_with_same_process_continuation` | 6.06% |
| `Term::clone` | 4.62% |
| `Term::drop` | 3.58% |
| `SipHasher::write` | 2.81% + 0.87% |
| `DreamModule::resolve_exported_function` | 2.56% |
| `op_loop_rec` | 1.68% |
| `dispatch_resolved_mfa` | 1.41% + 0.66% |
| `BifTable::lookup` | 0.60% |
| `ProcessBifTable::lookup` | 0.37% |

The HO lookup rows no longer appear in the filtered report. Before this change,
the same row had `BifTable::lookup` at 2.45% and visible lists/maps/ssl HO-table
lookup rows.

## Integrated Status

All covered workloads produced matching results on DREAM and C-BEAM.

| workload | D-raw ms | C-raw ms | D-cmp ms | C-cmp ms | ratio | status |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| ring | 25.28 | 120.90 | 6.51 | 1.64 | 3.97x | FAIL |
| sieve | 21.54 | 116.16 | 2.77 | 0.50 | 5.58x | FAIL |
| factorial | 245.74 | 709.32 | 226.97 | 591.57 | 0.38x | PASS |
| fib | 90.83 | 165.97 | 72.06 | 49.66 | 1.45x | PASS |
| gen_server | 27.16 | 112.47 | 8.38 | 1.72 | 4.88x | FAIL |
| mutual | 35.84 | 125.32 | 17.06 | 11.20 | 1.52x | FAIL |
| tailchain | 21.92 | 116.57 | 3.15 | 5.37 | 0.59x | PASS |
| callext | 49.62 | 137.43 | 30.84 | 28.40 | 1.09x | PASS |
| callext_bif | 49.64 | 143.80 | 30.87 | 32.28 | 0.96x | PASS |

## Interpretation

Keep the change. The focused A/B is a real `gen_server` win, and the profile
confirms the intended lookup rows moved. The full status row for `gen_server`
also moved from the previous documented 7.10x run to 4.88x here.

Remaining `gen_server` costs are now less about pure lookup probes and more
about dispatch loop work, term clone/drop, exported-function resolution,
monitor/demonitor work, and scheduler slot overhead.

## Validation

- `cargo check -p dreamvm-interp`
- `cargo test -p dreamvm-bif-erlang process_bif_index_resolution_matches_process_table_slots`
- `cargo test -p dreamvm-ir call_ext_caches_process_bif_index_when_resolver_is_extended`
- `cargo build --release -p dreamvm-cli`
- `DREAM_BIN=target/release/dreamvm REPS=11 WARMUP=1 scripts/perf-throughput.sh`
- `just gate`
