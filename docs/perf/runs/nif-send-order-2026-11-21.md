# NIF sends in signal order: hot BIF path cost (2026-11-21)

Ordering a NIF's sends with the calling process's turn events
(`dreamvm_core_bif::turn_signals`) adds a check at every BIF return site in the
interpreter and JIT. This records its cost on the `call_ext BIF` row of the
pre-C1/C3 basket.

## Settings

- Workload: `callext_bif_loop:run(5000000, [0])`, one `erlang:++/2` call_ext per
  iteration, run as `dreamvm run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam
  'callext_bif_loop:run/2' 5000000 "[0]"`. Both products print `[0]`.
- Baseline: integration `b01afe3ceb`. Candidate: that tip plus this change. Both are
  `cargo build --release -p dreamvm-cli` executables.
- `taskset -c 24-31 perf stat -e instructions:u`, six interleaved pairs, each side's
  minimum. The host was loaded (load average 45 to 100), so there is no timing claim.

## Result

| Design | Baseline min | Candidate min | Delta |
| --- | ---: | ---: | ---: |
| scope opened around each BIF call (rejected) | 3,485,736,396 | 4,466,666,684 | +28.14% |
| one scope per turn, one flag read per BIF return (kept) | 3,488,537,578 | 3,517,903,664 | +0.84% |
| A/A, baseline on both sides | 3,477,003,610 | 3,467,420,685 | -0.28% |

The kept design costs about six instructions per BIF call (one thread-local flag
read at the return site); the per-call scope's thread-local swap and closure cost
about two hundred.
