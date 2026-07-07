# callext_bif direct append A/B, 2026-07-07

## Question

After the static `erlang:++/2` early path and the ring pending-scan fix,
`callext_bif` was again the largest throughput row. A fresh frame-pointer
profile of `callext_bif_loop:run/2` showed the old intercept chain was gone.
The hot costs had moved to the static BIF dispatch layer itself:

- `dispatch_static_bif_call`
- `BifTable::dispatch`
- the `erlang:++/2` shim and append body
- `DispatchStep` drop and generic interpreter dispatch

The hypothesis was that the statically-safe `erlang:++/2` call_ext path could
keep the existing trace and reduction semantics while bypassing the generic
BIF registry dispatch, then avoid the append body's per-call `Vec` allocation
for short left operands.

## Change

`dreamvm-bif-erlang` now exposes a narrow direct `erlang:++/2` dispatch helper
that preserves panic isolation and `NativeOutcome` folding. `dreamvm-interp`
uses it only for the existing statically-safe `call_ext erlang:++/2` path,
after the normal trace gates and reduction charge. Other static BIFs still use
`BifTable::dispatch`.

The append body now keeps a short copied-left prefix in a fixed local buffer and
spills to `Vec` only for longer left operands. This preserves proper-list
validation and copy semantics, but removes the heap allocation for the
one-element left list in `callext_bif_loop`.

## Focused A/B

Frame-pointer release binaries, same host/load model as the rest of the
campaign:

```text
hyperfine --warmup 2 --runs 10 \
  '/tmp/dreamvm-callext-bif-fp run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam callext_bif_loop:run/2 5000000 "[0]"' \
  '/tmp/dreamvm-callext-bif-direct run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam callext_bif_loop:run/2 5000000 "[0]"' \
  '/tmp/dreamvm-callext-bif-direct-inline run crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam callext_bif_loop:run/2 5000000 "[0]"'

pre-direct:          965.3 ms +- 16.0 ms
direct dispatch:     936.7 ms +- 19.2 ms
direct plus inline:  913.8 ms +- 14.7 ms
```

The combined binary ran 1.06x faster than the pre-direct baseline and 1.03x
faster than the direct-only variant.

## Full Oracle

Normal release build:

```text
REPS=5 WARMUP=1 scripts/perf-throughput.sh

workload    | D-cmp ms | C-cmp ms | ratio
------------+----------+----------+------
callext_bif |   800.82 |    32.46 | 24.67
tailchain   |    75.67 |     5.34 | 14.17
mutual      |   130.13 |    11.34 | 11.48
fib         |   554.67 |    49.81 | 11.13
```

All covered workloads matched OTP. `callext_bif` remains the largest row, but
it moved from 27.46x in the previous REPS=5 oracle to 24.67x.

## Post-Fix Profile

The intended costs are gone from the focused profile:

- `BifTable::dispatch` no longer appears in the hot list.
- `RawVec::grow_one` no longer appears under `append_lists`.

The residual top costs are now generic interpreter dispatch, `op_gc_bif2`,
`DispatchStep` drop, trace gates, `BifTable::entry_view` for the dynamic cost,
and the real cons allocation in `append_lists`.

## v0.8 Conflict Check

Clear. The change does not touch `#[bif]` macro codegen, does not freeze the
public `Term` representation, and does not expand `ProcessBifCtx` or
`BifReturn`. It is a narrow interpreter dispatch shortcut for one static BIF
plus a local BIF body allocation cut.
