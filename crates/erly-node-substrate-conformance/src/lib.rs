//! NodeSubstrate conformance / test-double crate (ADR 0034): one trivial
//! gen_server-style host generic over
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate), proving the seam
//! abstracts the same host code over both a real `erly-node-blocking` `Node`
//! and a foreign-scheduler stub.
//!
//! This is **permanent test-only conformance infrastructure, not a shipped
//! capability**. The [`StubSubstrate`] it houses is the reference test-double
//! consumed across the host-crate test suites. Its job is to make the seam's
//! central claim executable: the host code below is byte-identical regardless
//! of which substrate drives it, and the `tests/cross_substrate.rs` harness
//! runs that one host loop against both `Node` and [`StubSubstrate`].
//!
//! The minimal host -- [`EchoHost`] -- models the shape of a real OTP-service
//! host (init, one `handle_call`, reply): on a `'$gen_call'` carrying
//! `{echo, X}` it replies `X`. The [`StubSubstrate`] is a hand-rolled
//! `NodeSubstrate` impl with an in-memory process table and a recorded outbound
//! queue -- the DREAM shape in miniature -- so a test can assert the host
//! called the substrate's reply op without any real I/O.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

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
    register_dead_pid_fails, register_non_local_pid_fails, register_pid_with_existing_name_fails,
    register_undefined_name_fails, register_whereis_unregister_round_trip,
    remote_pid_classifies_not_local_but_alive, reply_gen_call_returns_ok,
    reply_spawn_request_returns_ok, run_all, run_identity, run_signals, run_timers,
    send_to_alias_ref_records_attempt, send_to_local_pid_delivers_message,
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
