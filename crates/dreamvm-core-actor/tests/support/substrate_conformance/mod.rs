#![allow(
    dead_code,
    unused_imports,
    missing_docs,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc
)]
//! Conformance battery and reference test double for the
//! [`NodeSubstrate`] trait.
//!
//! Consumable by any `NodeSubstrate` implementor to prove its
//! implementation conforms to the OTP-faithful process semantics the
//! battery pins -- dreamvm, for instance, runs it against its own
//! substrate. It is a published crate (`publish = true`, inherited from
//! the workspace); depend on it as a `[dev-dependencies]` entry.
//!
//! Run the same OTP process-semantics scenarios against every substrate
//! implementation and the rules cannot drift silently. Each scenario
//! pins the OTP-correct outcome, cited to OTP source where the rule is
//! subtle, not merely that two substrates agree, so a shared regression
//! fails the suite too.
//!
//! [`StubSubstrate`] is the in-memory reference substrate: a
//! `NodeSubstrate` impl with no real I/O, used as a test double by
//! host-crate test suites. It records every outbound op in a queue so
//! a test can assert the host called the right substrate method
//! without spinning up a real node.
//!
//! ## Quick start
//!
//! [`StubSubstrate`] conforms to the identity and timer tiers of the
//! battery and is itself a [`ConformanceSubject`], so the suite runs
//! against it directly:
//!
//! ```ignore
//! use erly_node_substrate_conformance::{StubSubstrate, run_identity};
//!
//! let mut stub = StubSubstrate::new("conformance@stub");
//! run_identity(&mut stub);
//! ```ignore
//!
//! To validate your own substrate, implement [`ConformanceSubject`] on
//! a local newtype around your node handle (the orphan rule blocks an
//! impl on a foreign node type) and call [`run_all`] or one of the
//! tier-specific entry points.
//!
//! ## Background
//!
//! [`NodeSubstrate`] lifts OTP
//! process operations (spawn, send, monitor, link, register, reply)
//! into a single trait so host logic can be generic over the runtime.
//! The blocking and tokio node crates each implement it with their
//! own hand-rolled OTP process semantics; a third runtime would do
//! the same. The rules cannot be shared in one implementation because
//! they live at the runtime boundary, so the guard against drift is
//! an executable spec every implementation must satisfy. That spec is
//! this battery.
//!
//! If you are coming from Rust and have not worked with BEAM: OTP
//! process semantics cover how exit signals propagate between linked
//! processes, when a monitor fires `DOWN`, what reasons rewrite on
//! the way to a watcher (`kill` becomes `killed`), and the registry
//! rules for `register` / `whereis`. The battery pins each rule to
//! the OTP source clause it mirrors.
//!
//! ## Main entry points
//!
//! - [`ConformanceSubject`] - the seam: a substrate paired with the
//!   ability to drain and normalize one of its mailboxes. Implement
//!   this on a newtype around your node type.
//! - [`StubSubstrate`] - the reference test double. In-memory process
//!   table, recorded outbound op queue, deterministic timer wheel.
//! - [`run_all`] / [`run_identity`] / [`run_signals`] / [`run_timers`]
//!   - the battery entry points, one per tier plus the umbrella.
//! - [`EchoHost`] - a minimal gen_server-style host, generic over the
//!   substrate, used by the cross-substrate harness to prove one host
//!   code path runs over both a real node and the stub.
//! - [`Observed`] / [`DownTarget`] - the identity-free vocabulary the
//!   signal tier asserts on.
//!
//! ## Related crates
//!
//! - `erly-node-substrate` - the trait this crate exercises.
//! - `erly-node-blocking`, `erly-node-tokio` - real substrate
//!   implementations; their `tests/conformance.rs` invoke this battery.
//! - Host crates (`erly-file-host-core`, `erly-genserver-core`,
//!   and siblings) - depend on this crate as a dev-dependency to drive
//!   their cross-substrate suites against [`StubSubstrate`].
//! - `erly-symbols` - identity types (`Pid`, `Ref`, `Atom`, `NodeName`).
//! - `erly-etf` - the `Term` type carried in messages and reasons.
//!
//! ## Runtime stance and limitations
//!
//! Test-only. Add this crate under `[dev-dependencies]`; it is not
//! part of any shipped runtime surface. Sans-io throughout: the stub
//! performs no real I/O, and the battery drives the substrate through
//! synchronous trait methods only.
//!
//! The signal tier ([`run_signals`]) observes through mailbox
//! delivery, so it requires a substrate that actually delivers
//! signals. The [`StubSubstrate`]'s exit, link, and monitor ops are
//! recorded no-ops, so it runs only [`run_identity`] and
//! [`run_timers`]; signal delivery is exercised by the real node
//! crates' own test suites.

mod battery;
mod host;
mod observe;
mod stub;
mod subject;

pub use battery::{
    demonitor_by_name_stops_down, demonitor_stops_down, exit_kill_rewrites_reason_to_killed,
    exit_normal_to_non_trapping_is_ignored, fresh_spawn_classifies_local_and_alive,
    kill_is_untrappable, link_nonnormal_kills, link_normal_does_not_propagate,
    link_to_missing_pid_returns_error, link_to_trapping_delivers_exit,
    monitor_by_registered_name_fires_down_on_target_exit,
    monitor_by_unregistered_name_fires_noproc, monitor_down_on_exit, monitor_down_on_terminate,
    monitor_stale_incarnation_pid_fires_noproc, monitor_terminated_local_pid_fires_noproc,
    monitor_untraced_local_pid_fires_noproc, register_dead_pid_fails, register_non_local_pid_fails,
    register_pid_with_existing_name_fails, register_undefined_name_fails,
    register_whereis_unregister_round_trip, remote_pid_classifies_not_local_but_alive,
    reply_gen_call_returns_ok, reply_spawn_request_returns_ok, run_all, run_identity, run_signals,
    run_timers, send_to_alias_ref_records_attempt, send_to_local_pid_delivers_message,
    send_to_registered_name_delivers_to_pid, send_to_remote_name_records_attempt,
    send_to_remote_pid_records_attempt, send_to_unregistered_name_fails,
    spawn_local_named_atomically_registers, spawn_local_named_name_collision_returns_error,
    stale_incarnation_classifies_not_local, terminate_local_marks_pid_dead,
    timer_ops_report_support_consistently, trap_exit_delivers_signal, unlink_stops_propagation,
};
pub use host::{EchoHost, EchoObservation};
pub use observe::{DownTarget, Observed};
pub use stub::{StubError, StubOpLog, StubSubstrate, StubSubstrateOp};
pub use subject::ConformanceSubject;

// Types this crate's public surface hands back or demands, re-exported so a
// caller writing a `ConformanceSubject` impl or asserting on the stub's op
// log needs no direct dependency on the crate that defines them.
//
// `NodeSubstrate` and `SubstrateEvent` are the contract `EchoHost` is bounded
// on and the event `handle_event` takes; `MonitorDownTarget` and `Term` are
// what `EchoObservation` / `Observed` carry; the `erly-symbols` four are the
// identity vocabulary of `EchoHost::start` / `pid`, `StubSubstrateOp`, and
// `StubSubstrate`'s monitor model (`monitor_watcher`, `monitor_target`,
// `is_monitored`).
//
// `NodeSubstrate` is re-exported as an *authoring* surface -- a
// bring-your-own-runtime caller writes `impl NodeSubstrate for MyNode`
// against this root -- so the vocabulary of the trait's own methods
// comes with it: `GenCallEnvelope`, `LinkTarget`, `SendTarget`,
// `SpawnOptions`, `SpawnResponse` and `TimerError`.
pub use dreamvm_core_actor::substrate::{
    GenCallEnvelope, LinkTarget, MonitorDownTarget, NodeSubstrate, SendTarget, SpawnOptions,
    SpawnResponse, SubstrateEvent, TimerError,
};
pub use erly_etf::Term;
pub use erly_symbols::{Atom, MonitorTarget, NodeName, Pid, Ref};
