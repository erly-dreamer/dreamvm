# dreamvm-bif-runtime-tools

Status: skeleton (scope doc + layer-map slot + dependency edge; collectors land
when a consumer drives profiling -- v0.6-CONTINGENT)
Milestone: v0.6 (observability O8 -- stand up the crate; the collectors are
CONTINGENT per the observability design section 8)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## Profiler reality check (cprof works; eprof / fprof are call_time / return_to gated)

A key clarification, verified end-to-end (2026-06-19): OTP's `cprof`, `eprof`,
and `fprof` are **pure Erlang modules** in `lib/tools/src/`. They are not
NIFs and do not need this crate's collector surface -- they drive the
`erlang:trace_pattern/3` + `trace_info/2` + `trace/3` BIFs that already live in
`dreamvm-bif-erlang` / `dreamvm-trace`. DREAM loads OTP's own `cprof.beam` /
`eprof.beam` / `fprof.beam` and runs them on the interpreter. So the question
is purely "are the trace primitives complete enough," not "is the collector
wired."

- **`cprof` -- WORKS.** `cprof:start/0` installs the `{'_','_','_'}` wildcard
  `[call_count]` pattern, the workload's dispatch increments the per-MFA
  counters, `cprof:pause/0` freezes them, and `cprof:analyse/1` reads them back
  per-MFA via `trace_info({M,F,A}, call_count)`. The differential
  (`crates/dreamvm/tests/cprof_differential_probe.rs`, fixture `cprof_driver`)
  asserts the `{Mod, ModCount, [{MFA, Count}]}` structure and the deterministic
  call counts match C BEAM (OTP 29.0.1) exactly. Closing it took two trace
  fixes (see `dreamvm-trace.md` `call_count_paused`): the wildcard pattern now
  accumulates on the *concrete* MFA key (was a single `$all$` bucket that
  `trace_info` could not read per-MFA), and `pause` now preserves the counter
  as readable (was conflated with `false`, which clears it).
- **`eprof` -- BLOCKED on `call_time`.** `eprof` installs `[call_time]`
  patterns and collects via `trace_info(Mfa, call_time)` returning a per-MFA
  `[{Pid, Count, Sec, Usec}]` list (`eprof.erl::collect_bpdf`). DREAM accepts
  the `call_time` flag but ignores it and `trace_info(_, call_time)` returns
  `false`, so `eprof` does not crash but its `analyze` reports an empty profile
  (`collect_bpdf`'s `{call_time, false}` arm skips every MFA). The blocker is
  the **`call_time` per-MFA timing accumulator** (item 1 below) -- a real
  feature (call enter/exit timestamping in the interpreter), not a wiring gap.
- **`fprof` -- GREEN via the tracer-PROCESS path.** `fprof` sets
  `erlang:trace(P, true, [call, return_to, running, procs,
  garbage_collection, arity, timestamp, set_on_spawn])` with the
  `[{'_',[],[{message,{{cp,{caller}}}}]}]` local match-spec, and rebuilds the
  call tree from the `{trace_ts, Pid, call, {M,F,Arity}, {cp, CP}, TS}` +
  `{trace_ts, Pid, return_to, {M,F,A}, TS}` stream. DREAM emits all of these:
  the `{cp, CP}` annotation rides the `{caller}` match-spec result (5th
  element), `return_to` is emitted from `op_return` (gated on TRACE_RETURN_TO),
  and trace messages route to a designated tracer process via
  `route_trace_event` -> `deliver_external`. The full
  `fprof:profile([start])` -> `fprof:trace` -> `fprof:analyse` pipeline runs
  end-to-end on DREAM and the call-graph COUNTS match the C BEAM oracle
  (`crates/dreamvm/tests/fprof_differential_probe.rs`, `{go,6,helper,5}`).
  **Scoped out:** fprof's *default* `type = file` trace sink (what
  `fprof:apply/3` forces) opens a `dbg:trace_port(file, _)` linked-in
  `trace_file_drv` PORT to stream the raw trace to disk. DREAM has the in-VM
  `trace_ip_drv` + `ram_file_drv` linked-in drivers but not `trace_file_drv`;
  that native file-trace-driver subsystem is a separate port-crate build, out
  of the trace layer's scope. The probe drives fprof's documented "skip the
  file step, trace to a tracer process" path instead, which needs no
  `trace_file_drv`. A future consumer that requires the on-disk `fprof.trace`
  format would add the `trace_file_drv` driver to `dreamvm-port`.

The call COUNTS are deterministic across all three (verified against the
OTP oracle escripts); only the timing is volatile. cprof is the clean
differential and is now green; fprof is green via the tracer-process path
(scoped remainder: the `trace_file_drv` file sink above); eprof stays
CONTINGENT on the accumulator work below.

## What this crate is for

OTP's `runtime_tools` application ships two kinds of thing: the *trace
backends* (`:dbg`, `:ttb`, `:dyntrace`) and the *profiling collectors*
(`:fprof`, `:eprof`, `:msacc`, `:cprof`, `:cover`). DREAM's trace backends ride
`erlang:trace/3` + the shared primitives in `dreamvm-trace`; this crate is the
future home for the *profiling-collector* half -- the `:fprof` / `:eprof` /
`:msacc` / `:cprof` / `:cover` BIF surface.

## Why it is a skeleton today (not fabricated wiring)

The collectors are ERLY-OWNED. The erly workspace already provides
`erly-fprof`, `erly-eprof`, `erly-msacc`, `erly-cprof`, and `erly-cover` (plus
their `-blocking` / `-tokio` / `-types` variants). But -- verified against the
erly tree -- those crates are *format analyzers*: they `probe` / `parse` /
`iter_events` over OTP profiling artifacts (`fprof` trace dumps, `eprof`
analysis text, `cprof` / `msacc` / `cover` term output). They are not live
collectors that hook a running VM.

Turning them into a live BIF surface needs two things DREAM has no consumer for
yet:

1. The **`call_time` per-MFA accumulator** (`:eprof` / `:tprof` time mode).
   `call_count` is LANDED in `dreamvm-trace`'s `TraceRegistry`; `call_time` is
   v0.6-CONTINGENT (observability design section 8) -- promoted when a consumer
   drives time mode.
2. The **community-NIF / `runtime_tools` MFA dispatch** that routes
   `:fprof:trace/1`, `:eprof:start_profiling/1`, etc. into the collector (the
   interpreter-side interception, a separate L7 chunk).

Per the no-fabrication discipline (CLAUDE.md) and ADR 0005 (scope doc before
dependents), this crate stands up now with:

- its scope doc (this file);
- its layer-map slot (L6, the BIF tier);
- the dependency edge it will use -- `dreamvm-trace` (L5), for the shared
  per-MFA accumulator types (`call_count` / future `call_time` live on
  `TraceRegistry`).

The collectors are wired in when a real consumer lands, rather than inventing a
BIF surface with no live profiling pipeline behind it. This is the same
"out-of-scope is principled, deferred needs a real reason" discipline from
`scope-and-completeness.md`: the engineering reason for the deferral is "no
live `call_time` accumulator and no MFA-dispatch consumer yet," not "we'll get
to it later."

## What it will own (when wired)

- The `:fprof` / `:eprof` / `:cprof` / `:msacc` / `:cover` BIF surface,
  authored with `#[bif]` (ADR 0003), forwarding into the ERLY-OWNED collectors.
- The wiring from the per-MFA `call_count` / `call_time` accumulators on
  `dreamvm-trace`'s `TraceRegistry` into the collector output.

## DAG justification

Layer 6 (the BIF tier, alongside `dreamvm-bif-erlang` / `dreamvm-bif-crypto` /
...). Its only edge today is downward to `dreamvm-trace` (L5). When the
collectors are wired it will also name the ERLY-OWNED `erly-fprof` etc. (erly
crates, external to the DREAM layer graph -- always allowed). No upward or
same-layer DREAM edge.

## References

- `docs/design/beam-observability-surface.md` -- O8 (stand up the crate) +
  section 6 (`runtime_tools` breakdown) + section 8 v0.6-CONTINGENT (the
  `:fprof`/`:eprof`/`:msacc`/`:cprof`/`:cover` collectors land per consumer).
- `docs/crates/dreamvm-trace.md` -- the shared accumulator types this crate
  keys off.
- ERLY-OWNED collectors: `erly-fprof`, `erly-eprof`, `erly-msacc`,
  `erly-cprof`, `erly-cover` (erly workspace).
- ADR 0003 (`#[bif]` surface), ADR 0005 (scope doc before dependents),
  ADR 0006 (`dreamvm-` prefix).
