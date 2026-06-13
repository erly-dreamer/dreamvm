//! `dreamvm-bif-runtime-tools` -- the `runtime_tools` profiling-collector BIF
//! surface (skeleton; observability O8).
//!
//! ## What this crate is for
//!
//! OTP's `runtime_tools` application ships the trace backends (`:dbg`,
//! `:ttb`, `:dyntrace`) AND the profiling collectors (`:fprof`, `:eprof`,
//! `:msacc`, `:cprof`, `:cover`). DREAM's *trace* backends ride
//! `erlang:trace/3` + the shared primitives in `dreamvm-trace`; this crate is
//! the future home for the *profiling-collector* half.
//!
//! ## Why it is a skeleton today (not fabricated wiring)
//!
//! The collectors are **ERLY-OWNED** -- `erly-fprof`, `erly-eprof`,
//! `erly-msacc`, `erly-cprof`, and `erly-cover` exist in the erly workspace.
//! But those crates are *format analyzers* (they `probe` / `parse` /
//! `iter_events` over OTP profiling artifacts -- `fprof` trace dumps, `eprof`
//! analysis text, `cprof`/`msacc`/`cover` term output), not live collectors
//! that hook a running VM. Turning them into a live BIF surface needs two
//! things DREAM does not have a consumer for yet:
//!
//! 1. The **`call_time` per-MFA accumulator** (`:eprof` / `:tprof` time mode).
//!    `call_count` is LANDED in `dreamvm-trace`'s `TraceRegistry`; `call_time`
//!    is v0.6-CONTINGENT (see the observability design, section 8) -- it is
//!    promoted when a consumer drives time mode.
//! 2. The **community-NIF / `runtime_tools` MFA dispatch** that routes
//!    `:fprof:trace/1`, `:eprof:start_profiling/1`, etc. into the collector.
//!
//! Per ADR 0005 (scope doc before dependents) and the no-fabrication
//! discipline, this crate stands up with its scope doc + the dependency edge
//! it will use (`dreamvm-trace` for the shared accumulator types), and the
//! collectors are wired in when a real consumer lands -- rather than inventing
//! a BIF surface with no live profiling pipeline behind it.
//!
//! See `docs/crates/dreamvm-bif-runtime-tools.md` and
//! `docs/design/beam-observability-surface.md` (O8 + the v0.6-CONTINGENT
//! profiling-collector entry).

// Intentionally empty surface: the BIF collectors land when a consumer drives
// profiling (v0.6-CONTINGENT). The crate exists now to hold the scope doc,
// claim the layer-map slot, and pin the dependency edge.
