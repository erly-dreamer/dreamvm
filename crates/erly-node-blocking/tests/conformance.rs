//! `erly-node-blocking`'s `Node` conforms to the `NodeSubstrate` battery.
//!
//! Runs the shared cross-substrate conformance battery (the executable spec of
//! `NodeSubstrate`, in `erly-node-substrate-conformance`) against a real blocking
//! `Node`. The same battery runs against `erly-node-tokio` and the foreign stub;
//! running one spec against every implementor is what guards the
//! independently-hand-rolled OTP process semantics against drift -- the rules
//! cannot be shared across the substrates (see `docs/stewardship/beam-compatibility.md`), so a
//! behavioural differential is the only guard.
//!
//! Each conformance scenario lives as its own `#[test]` rather than bundled
//! through `run_all`, so nextest reports per-scenario pass/fail and a single
//! failing scenario does not mask any sibling regression. Every scenario builds
//! a fresh `Node` via `with_node`, which also keeps the OS-level shutdown path
//! exercised once per scenario rather than once per binary.
//!
//! The only blocking-specific code here is `observe`: it normalizes the
//! blocking mailbox's read API into the battery's identity-free [`Observed`]
//! vocabulary. The starkest normalization is a non-trapping kill, which surfaces
//! here as a slot-death `Err(MailboxError::Killed { reason })` rather than an
//! in-band event.

use std::time::Duration;

use erly_node_blocking::{
    GlobalStrategy, Mailbox, MailboxError, MailboxEvent, MailboxOverflowPolicy, NetKernelStrategy,
    Node, NodeConfig, NodeMode,
};
use erly_node_substrate_conformance::{ConformanceSubject, DownTarget, Observed};
use erly_symbols::NodeName;

/// A local newtype so the orphan rule lets this test crate implement the
/// foreign `ConformanceSubject` trait for the foreign `Node`.
struct BlockingSubject(Node);

impl ConformanceSubject for BlockingSubject {
    type Substrate = Node;

    fn substrate(&mut self) -> &mut Node {
        &mut self.0
    }

    fn observe(mailbox: &mut Mailbox) -> Vec<Observed> {
        let mut out = Vec::new();
        loop {
            match mailbox.try_recv() {
                Ok(Some(MailboxEvent::Message(t))) => out.push(Observed::Message(t)),
                Ok(Some(MailboxEvent::Exit { reason, .. })) => out.push(Observed::Exit { reason }),
                Ok(Some(MailboxEvent::MonitorDown { reason, target, .. })) => {
                    out.push(Observed::Down {
                        reason,
                        target: classify_down_target(&target),
                    })
                }
                // Other variants (GenCall / SysCall) are not exercised by the
                // signal battery; ignore any that slip in.
                Ok(Some(_)) => {}
                Ok(None) => break,
                // A non-trapping kill is a slot-death, not an in-band event.
                Err(MailboxError::Killed { reason }) => {
                    out.push(Observed::Killed { reason });
                    break;
                }
            }
        }
        out
    }
}

/// Classify the typed `target` of a `MailboxEvent::MonitorDown` into the
/// identity-free [`DownTarget`] shape: `Pid` -> `DownTarget::Pid` (identity
/// stripped); `Name { name, .. }` -> `DownTarget::Name { name }` (the atom
/// is stable across substrates, so it is preserved).
fn classify_down_target(target: &erly_node_substrate::MonitorDownTarget) -> DownTarget {
    match target {
        erly_node_substrate::MonitorDownTarget::Pid(_) => DownTarget::Pid,
        erly_node_substrate::MonitorDownTarget::Name { name, .. } => {
            DownTarget::Name { name: name.clone() }
        }
    }
}

fn node() -> Node {
    let config = NodeConfig {
        name: NodeName::parse("conformance@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse().expect("valid bind addr"),
        creation: 1,
        epmd: erly_epmd::blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
        spawn_defer_timeout: None,
    };
    Node::start_no_epmd(config).expect("node starts")
}

/// Build a fresh subject + scenario harness. The closure receives a `&mut
/// BlockingSubject`; the node is shut down cleanly after the scenario returns.
fn with_node(scenario: impl FnOnce(&mut BlockingSubject)) {
    let mut subject = BlockingSubject(node());
    scenario(&mut subject);
    subject.0.shutdown().expect("node shuts down");
}

// ---------------------------------------------------------------------------
// Identity tier
// ---------------------------------------------------------------------------

#[test]
fn fresh_spawn_classifies_local_and_alive() {
    with_node(erly_node_substrate_conformance::fresh_spawn_classifies_local_and_alive);
}

#[test]
fn remote_pid_classifies_not_local_but_alive() {
    with_node(erly_node_substrate_conformance::remote_pid_classifies_not_local_but_alive);
}

#[test]
fn stale_incarnation_classifies_not_local() {
    with_node(erly_node_substrate_conformance::stale_incarnation_classifies_not_local);
}

#[test]
fn register_whereis_unregister_round_trip() {
    with_node(erly_node_substrate_conformance::register_whereis_unregister_round_trip);
}

#[test]
fn terminate_local_marks_pid_dead() {
    with_node(erly_node_substrate_conformance::terminate_local_marks_pid_dead);
}

#[test]
fn spawn_local_named_atomically_registers() {
    with_node(erly_node_substrate_conformance::spawn_local_named_atomically_registers);
}

#[test]
fn register_undefined_name_fails() {
    with_node(erly_node_substrate_conformance::register_undefined_name_fails);
}

#[test]
fn register_dead_pid_fails() {
    with_node(erly_node_substrate_conformance::register_dead_pid_fails);
}

#[test]
fn register_pid_with_existing_name_fails() {
    with_node(erly_node_substrate_conformance::register_pid_with_existing_name_fails);
}

#[test]
fn register_non_local_pid_fails() {
    with_node(erly_node_substrate_conformance::register_non_local_pid_fails);
}

// ---------------------------------------------------------------------------
// Signal tier
// ---------------------------------------------------------------------------

#[test]
fn monitor_down_on_terminate() {
    with_node(erly_node_substrate_conformance::monitor_down_on_terminate);
}

#[test]
fn monitor_down_on_exit() {
    with_node(erly_node_substrate_conformance::monitor_down_on_exit);
}

#[test]
fn trap_exit_delivers_signal() {
    with_node(erly_node_substrate_conformance::trap_exit_delivers_signal);
}

#[test]
fn exit_normal_to_non_trapping_is_ignored() {
    with_node(erly_node_substrate_conformance::exit_normal_to_non_trapping_is_ignored);
}

#[test]
fn exit_kill_rewrites_reason_to_killed() {
    with_node(erly_node_substrate_conformance::exit_kill_rewrites_reason_to_killed);
}

#[test]
fn kill_is_untrappable() {
    with_node(erly_node_substrate_conformance::kill_is_untrappable);
}

#[test]
fn link_normal_does_not_propagate() {
    with_node(erly_node_substrate_conformance::link_normal_does_not_propagate);
}

#[test]
fn link_nonnormal_kills() {
    with_node(erly_node_substrate_conformance::link_nonnormal_kills);
}

#[test]
fn link_to_trapping_delivers_exit() {
    with_node(erly_node_substrate_conformance::link_to_trapping_delivers_exit);
}

#[test]
fn link_to_missing_pid_returns_error() {
    with_node(erly_node_substrate_conformance::link_to_missing_pid_returns_error);
}

#[test]
fn unlink_stops_propagation() {
    with_node(erly_node_substrate_conformance::unlink_stops_propagation);
}

#[test]
fn demonitor_stops_down() {
    with_node(erly_node_substrate_conformance::demonitor_stops_down);
}

#[test]
fn monitor_by_unregistered_name_fires_noproc() {
    with_node(erly_node_substrate_conformance::monitor_by_unregistered_name_fires_noproc);
}

#[test]
fn monitor_untraced_local_pid_fires_noproc() {
    with_node(erly_node_substrate_conformance::monitor_untraced_local_pid_fires_noproc);
}

#[test]
fn monitor_terminated_local_pid_fires_noproc() {
    with_node(erly_node_substrate_conformance::monitor_terminated_local_pid_fires_noproc);
}

#[test]
fn monitor_stale_incarnation_pid_fires_noproc() {
    with_node(erly_node_substrate_conformance::monitor_stale_incarnation_pid_fires_noproc);
}

#[test]
fn monitor_by_registered_name_fires_down_on_target_exit() {
    with_node(
        erly_node_substrate_conformance::monitor_by_registered_name_fires_down_on_target_exit,
    );
}

#[test]
fn demonitor_by_name_stops_down() {
    with_node(erly_node_substrate_conformance::demonitor_by_name_stops_down);
}

#[test]
fn send_to_local_pid_delivers_message() {
    with_node(erly_node_substrate_conformance::send_to_local_pid_delivers_message);
}

#[test]
fn send_to_registered_name_delivers_to_pid() {
    with_node(erly_node_substrate_conformance::send_to_registered_name_delivers_to_pid);
}

#[test]
fn send_to_unregistered_name_fails() {
    with_node(erly_node_substrate_conformance::send_to_unregistered_name_fails);
}

#[test]
fn send_to_remote_pid_records_attempt() {
    with_node(erly_node_substrate_conformance::send_to_remote_pid_records_attempt);
}

#[test]
fn send_to_remote_name_records_attempt() {
    with_node(erly_node_substrate_conformance::send_to_remote_name_records_attempt);
}

#[test]
fn send_to_alias_ref_records_attempt() {
    with_node(erly_node_substrate_conformance::send_to_alias_ref_records_attempt);
}

#[test]
fn spawn_local_named_name_collision_returns_error() {
    with_node(erly_node_substrate_conformance::spawn_local_named_name_collision_returns_error);
}

#[test]
fn reply_gen_call_returns_ok() {
    with_node(erly_node_substrate_conformance::reply_gen_call_returns_ok);
}

#[test]
fn reply_spawn_request_returns_ok() {
    with_node(erly_node_substrate_conformance::reply_spawn_request_returns_ok);
}

// ---------------------------------------------------------------------------
// Timer tier
// ---------------------------------------------------------------------------

/// The blocking node hosts no timer wheel, so it inherits the trait's
/// unsupported default: this scenario asserts both timer ops report
/// `TimerError::Unsupported` (the tolerant path of the cross-substrate contract).
#[test]
fn timer_ops_report_support_consistently() {
    with_node(erly_node_substrate_conformance::timer_ops_report_support_consistently);
}
