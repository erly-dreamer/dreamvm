# `callext_bif` combined call-profile gate

Date: 2026-07-07

## Question

After the direct `erlang:++/2` dispatch chunk, the residual
`callext_bif_loop:run/2` profile still showed the trace/profile fast-zero gates
on the hot path. Each static BIF dispatch called the call-count, call-time, and
call-memory helpers separately, so the default no-profile path paid three
slot-scoped VM-registry probes before all three returned.

Can the interpreter preserve Chain B semantics while collapsing that default
gate to one probe?

## Change

`dreamvm-bif-erlang::trace` now exposes `call_profile_activity`,
`any_call_profile_active`, and `call_profile_enter`.

`call_profile_enter` reads the three active-session counters through one
slot-scoped registry borrow. It still preserves the OTP split:

- `call_count` fires independent of per-process `TRACE_CALLS`.
- `call_time` and `call_memory` require per-process `TRACE_CALLS`.
- The existing detailed helpers still own the active-session slow paths.

The interpreter's existing local-call, apply-intercept, static-BIF, and direct
append call-enter hooks now use the combined helper. Direct process-BIF
dispatch and bytecode `Apply` / `ApplyLast` user-module fallbacks are separate
profile-coverage questions and were not changed by this optimization.

## Focused A/B

Built the exact branch base and patched binary in the isolated worktree target,
then ran:

```bash
hyperfine --warmup 2 --runs 10 \
  --command-name base \
  '/tmp/dreamvm-callext-profile-base run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"' \
  --command-name fast \
  '/tmp/dreamvm-callext-profile-fast run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam "callext_bif_loop:run/2" 5000000 "[0]"'
```

| binary | mean | range |
| --- | ---: | ---: |
| base | 941.7ms +- 49.8ms | 907.4ms to 1036.3ms |
| fast | 820.8ms +- 37.3ms | 789.1ms to 898.9ms |

`fast` ran 1.15x +- 0.08 faster than `base`.

## Checks

- `cargo fmt --all --check`
- `cargo test -p dreamvm-bif-erlang call_profile_enter_counts_without_trace_flags --lib`
- `cargo check -p dreamvm-bif-erlang -p dreamvm-interp`
- `DREAM_BIN=/tmp/dreamvm-callext-profile-fast REPS=5 WARMUP=1 scripts/perf-throughput.sh`

The full throughput oracle matched OTP on every covered workload. In that run,
`callext_bif` moved to 23.37x; the previous full oracle after direct append
dispatch was 24.67x. Other rows were load-sensitive and are not headline
evidence for this narrow change.

## v0.8 Check

Clear. The change does not freeze the `Term` representation, does not change the
`#[bif]` macro fast-entry surface, does not expand `ProcessBifCtx`, and does not
alter `BifReturn` or apply-fun shape. It only combines default-off
observability gate checks before dispatching through the same trace/profile
helpers.
