//! `dreamvm-trace` -- shared BEAM trace/observability primitives (layer 5).
//!
//! The container-independent core of DREAM's tracing substrate, extracted
//! (observability O8) from the scatter it previously lived in:
//! `dreamvm-process/src/trace_flags.rs` (the `F_TRACE_*` constants) and
//! `dreamvm-bif-erlang/src/trace.rs` (the registry types, the match-spec
//! storage, and the timestamp/message builders). One home that the BIF
//! surface (`dreamvm-bif-erlang`, L6), the interpreter (`dreamvm-interp`, L7),
//! and the scheduler (`dreamvm-sched`, L7) all depend on, instead of reaching
//! up into the BIF crate.
//!
//! ## What lives here (and what does NOT)
//!
//! IN -- the pure, ownership-agnostic primitives:
//!
//! - [`flags`] -- the `F_TRACE_*` / timestamp-type bitmask constants and the
//!   flag-name <-> bitmask helpers.
//! - [`registry`] -- per-MFA match-spec storage ([`registry::MatchSpecValue`],
//!   [`registry::MfaKey`], [`registry::TraceRegistry`]), the per-session map
//!   ([`registry::SessionMap`]), and the opaque session handle
//!   ([`registry::TraceSessionHandle`]).
//! - [`message`] -- the timestamp builders + the `{trace, ...}` ->
//!   `{trace_ts, ...}` chokepoint ([`message::finish_trace_message`]), the
//!   per-call match-spec verdict ([`message::CallTraceDecision`]), and the
//!   system-monitor snapshot value ([`message::SystemMonitorSnapshot`]).
//!
//! OUT -- the per-VM-container-coupled glue (stays in `dreamvm-bif-erlang`):
//!
//! - the `VmRegistries` container that embeds a `SessionMap`;
//! - the `emit_*_event` family (it walks the per-VM session map);
//! - `maybe_increment_call_count` (reads per-VM fast-path counters);
//! - the `monitor_store()` / `get_system_monitor_snapshot()` reader;
//! - the `erlang:trace*` BIF surface itself (it is the BIF layer).
//!
//! That boundary is what keeps this crate at layer 5: it depends only on
//! `dreamvm-term` (L4) + `erly-symbols`, so it can sit below every trace
//! consumer without a cycle.

pub mod flags;
pub mod message;
pub mod registry;
