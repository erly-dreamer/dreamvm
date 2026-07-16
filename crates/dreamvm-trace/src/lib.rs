//! `dreamvm-trace` -- shared BEAM trace/observability primitives (layer 5).
//!
//! The container-independent core of DREAM's tracing substrate. It gives the
//! BIF surface (`dreamvm-bif-erlang`, L6), interpreter (`dreamvm-interp`, L7),
//! and scheduler (`dreamvm-sched`, L7) one lower-layer home for trace flags,
//! registries, match specifications, timestamps, and message builders.
//!
//! ## Ownership
//!
//! This crate owns the pure, ownership-agnostic primitives:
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
//! `dreamvm-bif-erlang` owns the per-VM glue:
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
