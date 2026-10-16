//! DREAM's shared BEAM tracing model: trace flag bits, the per-MFA
//! match-spec table, per-session trace state, and timestamp snapshots.
//!
//! It holds the pure data the trace BIFs, the interpreter, and the
//! scheduler all read and write, so the flag bits, the pattern table, and
//! the timestamp shape stay consistent across every trace consumer. Most
//! application authors do not use this crate directly; the tracing API is
//! surfaced through `dreamvm-native` and the `erlang:trace*` BIFs.
//!
//! # Example
//!
//! The flag bits, pattern table, and timestamp snapshot are plain data and
//! need no live VM:
//!
//! ```
//! use dreamvm_trace::{
//!     flags,
//!     message,
//!     registry::{MfaKey, MatchSpecValue, TraceRegistry},
//! };
//!
//! // Decode a trace flag atom to its bitmask, as erlang:trace/3 does.
//! let call = flags::flag_from_atom("call").unwrap();
//! assert_eq!(call, flags::TRACE_CALLS);
//!
//! // Record a call-trace pattern for a module/function/arity triple.
//! let mut reg = TraceRegistry::default();
//! let key = MfaKey {
//!     module: "lists".into(),
//!     function: "reverse".into(),
//!     arity: 2,
//! };
//! reg.patterns.insert(key.clone(), MatchSpecValue::Enable);
//! assert!(matches!(reg.patterns.get(&key), Some(MatchSpecValue::Enable)));
//!
//! // The timestamp is sampled before destination-owned message construction.
//! assert_eq!(message::snapshot_timestamp(0), message::TraceTimestampSnapshot::None);
//! ```
//!
//! # Background: BEAM tracing
//!
//! BEAM tracing lets a tool observe call, send, receive, return, spawn, and
//! garbage-collection events on a target process. `erlang:trace/3` turns
//! tracing on for a process and selects which event classes to emit;
//! `erlang:trace_pattern/3` selects which module, function, and arity
//! triples produce `call` events. A trace session owns one set of tracee
//! flags, independent global, local, and meta pattern tables, and one tracer
//! destination. The `dbg`,
//! `seq_trace`, and system-monitor tools all build on this substrate. OTP
//! 27 adds named sessions via `trace:session_create/3`; this crate models
//! both the legacy default session (id 0) and named ones.
//!
//! # Main entry points
//!
//! - [`flags`] for the `F_TRACE_*` bitmask constants and the atom/bitmask
//!   conversions used by `erlang:trace/3` and `trace_info/2`.
//! - [`registry`] for per-session trace state: [`registry::TraceRegistry`],
//!   [`registry::SessionMap`], [`registry::MfaKey`], and
//!   [`registry::MatchSpecValue`].
//! - [`message`] for [`message::snapshot_timestamp`] and the
//!   [`message::SystemMonitorSnapshot`] thresholds.
//!
//! # Related crates
//!
//! - `dreamvm-native`: the embedding facade that surfaces the tracing API.
//! - `dreamvm-bif-erlang`: the `erlang:trace*`, `erlang:trace_pattern*`,
//!   and `erlang:system_monitor*` BIF surface, plus the `emit_*_event`
//!   family that drives these builders.
//! - `dreamvm-term`: detached meta tracer state and canonical identities.
//!
//! # Runtime stance
//!
//! Pure data and timestamp sampling: no I/O, no scheduler, no per-VM container.
//! The crate depends only on `dreamvm-term` and `erly-symbols`. It does not
//! own the per-VM session container, the emit helpers, or the BIF surface;
//! those live in `dreamvm-bif-erlang`. Timestamps read a process-wide
//! monotonic source and cannot fail.

pub mod flags;
pub mod message;
pub mod registry;
