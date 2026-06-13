# dreamvm-bif-runtime-tools

Status: skeleton (scope doc + layer-map slot + dependency edge; collectors land
when a consumer drives profiling -- v0.6-CONTINGENT)
Milestone: v0.6 (observability O8 -- stand up the crate; the collectors are
CONTINGENT per the observability design section 8)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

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
