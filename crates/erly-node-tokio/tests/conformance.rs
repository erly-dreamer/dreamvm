//! `erly-node-tokio`'s `Node` conforms to the `NodeSubstrate` battery.
//!
//! Runs the shared cross-substrate conformance battery (the executable spec of
//! `NodeSubstrate`, in `erly-node-substrate-conformance`) against a real tokio
//! `Node`, via a `NodeSubstrateGuard` held for the duration of each scenario.
//! The same battery runs against `erly-node-blocking` and the foreign stub;
//! running one spec against every implementor is what guards the
//! independently-hand-rolled OTP process semantics against drift (the rules
//! cannot be shared across the substrates, see `docs/stewardship/beam-compatibility.md`).
//!
//! Each conformance scenario lives as its own `#[test]` rather than bundled
//! through `run_all`, so nextest reports per-scenario pass/fail and a single
//! failing scenario does not mask any sibling regression. Every scenario builds
//! a fresh `Node` and acquires a fresh guard.
//!
//! The signal scenarios are entirely synchronous against the locked core (exit /
//! link / monitor mutate state and enqueue mailbox events in-band, no runtime
//! tick needed), so a single guard acquisition drives each scenario. The
//! only tokio-specific code is `observe`, normalizing the async mailbox's read
//! API into the battery's identity-free [`Observed`] vocabulary -- here a
//! non-trapping kill is an in-band `Killed` event (vs the blocking node's
//! slot-death error).

use std::time::Duration;

use erly_node_substrate_conformance::{ConformanceSubject, DownTarget, Observed};
use erly_node_tokio::{
    AsyncMailbox, MailboxError, MailboxEvent, MailboxOverflowPolicy, Node, NodeConfig, NodeMode,
    NodeSubstrateGuard,
};
use erly_symbols::NodeName;

/// A local newtype holding the substrate guard, so the orphan rule lets this
/// test crate implement the foreign `ConformanceSubject` for the foreign guard.
/// The guard is held for the scenario's duration; every op is synchronous on the
/// locked core, so no other lock acquisition is needed.
struct TokioSubject<'a> {
    guard: NodeSubstrateGuard<'a>,
}

impl<'a> ConformanceSubject for TokioSubject<'a> {
    type Substrate = NodeSubstrateGuard<'a>;

    fn substrate(&mut self) -> &mut NodeSubstrateGuard<'a> {
        &mut self.guard
    }

    fn observe(mailbox: &mut AsyncMailbox) -> Vec<Observed> {
        let mut out = Vec::new();
        loop {
            match mailbox.try_recv() {
                Ok(Some(MailboxEvent::Message(t))) => out.push(Observed::Message(t)),
                Ok(Some(MailboxEvent::Exit { reason, .. })) => out.push(Observed::Exit { reason }),
                // A non-trapping kill is delivered in-band as a `Killed` event
                // (the blocking node surfaces it as a slot-death error instead).
                Ok(Some(MailboxEvent::Killed { reason, .. })) => {
                    out.push(Observed::Killed { reason })
                }
                Ok(Some(MailboxEvent::MonitorDown { reason, target, .. })) => {
                    out.push(Observed::Down {
                        reason,
                        target: classify_down_target(&target),
                    })
                }
                // GenCall / SysCall do not appear in the conformance battery
                // (it tests base mailbox semantics, not the decode hook).
                Ok(Some(MailboxEvent::GenCall { .. } | MailboxEvent::SysCall { .. })) => {}
                Ok(None) => break,
                Err(MailboxError::Closed) => break,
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

fn config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("conformance@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse().expect("valid bind addr"),
        creation: 1,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        ..NodeConfig::default()
    }
}

/// Build a fresh node and return it. The caller acquires the substrate guard
/// inside the scenario so the guard's lifetime ends before the node drops.
/// One `Node` per scenario keeps nextest's per-test failure isolation honest.
fn fresh_node() -> Node {
    Node::new(config()).expect("node builds")
}

/// Macro: run one battery scenario against a fresh tokio `Node`. The
/// generic-on-`C` battery fn cannot flow through a higher-ranked closure binding
/// without ICE-style "implementation of FnOnce is not general enough" errors, so
/// each scenario inlines the lock-acquire / call / drop sequence.
macro_rules! scenario {
    ($name:ident) => {
        #[tokio::test]
        async fn $name() {
            let node = fresh_node();
            {
                let guard = node.substrate().await;
                let mut subject = TokioSubject { guard };
                erly_node_substrate_conformance::$name(&mut subject);
            }
        }
    };
}

// ---------------------------------------------------------------------------
// Identity tier
// ---------------------------------------------------------------------------

scenario!(fresh_spawn_classifies_local_and_alive);
scenario!(remote_pid_classifies_not_local_but_alive);
scenario!(stale_incarnation_classifies_not_local);
scenario!(register_whereis_unregister_round_trip);
scenario!(terminate_local_marks_pid_dead);
scenario!(spawn_local_named_atomically_registers);
scenario!(register_undefined_name_fails);
scenario!(register_dead_pid_fails);
scenario!(register_pid_with_existing_name_fails);
scenario!(register_non_local_pid_fails);

// ---------------------------------------------------------------------------
// Signal tier
// ---------------------------------------------------------------------------

scenario!(monitor_down_on_terminate);
scenario!(monitor_down_on_exit);
scenario!(trap_exit_delivers_signal);
scenario!(exit_normal_to_non_trapping_is_ignored);
scenario!(exit_kill_rewrites_reason_to_killed);
scenario!(kill_is_untrappable);
scenario!(link_normal_does_not_propagate);
scenario!(link_nonnormal_kills);
scenario!(link_to_trapping_delivers_exit);
scenario!(link_to_missing_pid_returns_error);
scenario!(unlink_stops_propagation);
scenario!(demonitor_stops_down);
scenario!(monitor_by_unregistered_name_fires_noproc);
scenario!(monitor_untraced_local_pid_fires_noproc);
scenario!(monitor_terminated_local_pid_fires_noproc);
scenario!(monitor_stale_incarnation_pid_fires_noproc);
scenario!(monitor_by_registered_name_fires_down_on_target_exit);
scenario!(demonitor_by_name_stops_down);
scenario!(send_to_local_pid_delivers_message);
scenario!(send_to_registered_name_delivers_to_pid);
scenario!(send_to_unregistered_name_fails);
scenario!(send_to_remote_pid_records_attempt);
scenario!(send_to_remote_name_records_attempt);
scenario!(send_to_alias_ref_records_attempt);
scenario!(spawn_local_named_name_collision_returns_error);
scenario!(reply_gen_call_returns_ok);
scenario!(reply_spawn_request_returns_ok);

// ---------------------------------------------------------------------------
// Timer tier -- the tokio node hosts no wheel, so both ops report
// `TimerError::Unsupported` (the tolerant path of the cross-substrate contract).
// ---------------------------------------------------------------------------

scenario!(timer_ops_report_support_consistently);
