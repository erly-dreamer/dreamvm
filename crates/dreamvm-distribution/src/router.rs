//! Incoming distribution control-message router.
//!
//! Translates decoded `erly_erldist::DistMessage` variants into DREAM process
//! operations: mailbox delivery, signal queue insertions, and monitor table
//! updates.  This is the seam between the dist protocol and the process model.
//!
//! # Design
//!
//! `route_message` is a pure function: it takes the decoded message, the local
//! process table, and the atom table, then applies the BEAM-faithful routing
//! rules.  No I/O; no async.  The caller (`DistClient`) drives the connection
//! loop and calls this function for each `DistEvent::Message`.
//!
//! # OTP citations
//!
//! - `SEND` / `SEND_SENDER` routing: `dist.c case DOP_SEND` (line 2519)
//!   -- `erts_proc_lookup` + `erts_queue_message`.
//! - `EXIT` / `EXIT2` routing: `dist.c case DOP_EXIT` (line 2747); signal pushed via
//!   `erts_proc_sig_send_exit` which enqueues onto the signal queue
//!   (`erl_proc_sig_queue.c`).
//! - `LINK` routing: `dist.c case DOP_LINK` (line 2223); `erts_proc_sig_send_link`.
//! - `MONITOR_P` routing: `dist.c case DOP_MONITOR_P` (line 2340); `erts_proc_sig_send_monitor`.
//! - `MONITOR_P_EXIT` routing: `dist.c case DOP_MONITOR_P_EXIT` (line 2688); `erts_proc_sig_send_monitor_down`.
//! - `DEMONITOR_P` routing: `dist.c:2502-2518`; remove the monitor entry.
//! - `UNLINK_ID` / `UNLINK_ID_ACK`: `dist.c:2476-2499`; OTP-23 unlink protocol.
//! - `REG_SEND`: `dist.c:2453-2460`; lookup the registered name, queue the message.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_process::{ExitReason, ProcessTable, signal_queue::Signal};
use dreamvm_term::{Pid as DreamPid, Repr, Term};
use erly_erldist_tokio::{DistMessage, MonitorTarget};
use erly_symbols::Pid as ErlPid;

use crate::term_conv::etf_to_dream;

/// The outcome of routing a single incoming distribution message.
///
/// Callers inspect this to decide whether a signal wakeup is needed (a process
/// received a message or signal and may now be runnable).
#[derive(Debug)]
pub enum RouteOutcome {
    /// The message was delivered to a local pid's mailbox.
    Delivered {
        /// The pid that received the message.
        to: ErlPid,
    },
    /// A signal was pushed onto a local pid's signal queue.
    SignalPushed {
        /// The pid that received the signal.
        to: ErlPid,
    },
    /// The target pid was not in the local process table (process already
    /// exited). The message is silently dropped per BEAM semantics.
    ///
    /// OTP: `erts_proc_lookup` can return NULL in `dist.c case DOP_SEND` (line 2519);
    /// the send is silently discarded.
    Dropped,
    /// The message was an unsupported opcode or a shape DREAM does not
    /// handle at v0.3; logged and skipped.
    Skipped {
        /// Human-readable reason.
        reason: &'static str,
    },
}

/// Route a single decoded distribution message to the appropriate local process.
///
/// # Arguments
///
/// - `msg`: the decoded distribution control message from `erly-erldist`.
/// - `table`: mutable reference to the local process table.
/// - `atom_table`: the shared atom intern table; used for ETF->DREAM term conversion.
///
/// # BEAM compatibility
///
/// All routing rules follow OTP's `dist.c` dispatch table (`erts_do_net_exits`
/// and the per-opcode handlers).  Deviations are documented inline.
pub fn route_message(
    msg: Box<DistMessage>,
    table: &mut ProcessTable,
    atom_table: &Arc<AtomTable>,
) -> RouteOutcome {
    match *msg {
        // -----------------------------------------------------------------------
        // SEND (op 2 / 12) -- deliver a message to a local pid by pid.
        //
        // OTP: `dist.c case DOP_SEND` (line 2519) -- `erts_proc_lookup` + `erts_queue_message`.
        // -----------------------------------------------------------------------
        DistMessage::Send { to, message, .. } => {
            match etf_to_dream(&message, atom_table) {
                Ok(dream_msg) => {
                    let target = to.clone();
                    if table.send(&target, dream_msg) {
                        // Wakeup: a process parked on `receive` must be
                        // rescheduled when a message arrives.  Push the target
                        // pid into `pending_signal_wakeups`; the scheduler
                        // drains this buffer after each slot and calls
                        // `pool.wake` for any process that is still `Waiting`.
                        //
                        // OTP: `erts_proc_notify_new_msg` / `erts_queue_message`
                        // sets the ERTS_PROC_LOCKS_NEED_WRITE bit which causes
                        // the scheduler to re-examine the process.
                        table.pending_signal_wakeups.push(target.clone());
                        RouteOutcome::Delivered { to: target }
                    } else {
                        // Dead pid: silently drop per BEAM semantics.
                        RouteOutcome::Dropped
                    }
                }
                Err(_) => RouteOutcome::Skipped {
                    reason: "SEND payload contains unsupported ETF shape at v0.3",
                },
            }
        }

        // -----------------------------------------------------------------------
        // SEND_SENDER (op 22 / 23) -- same delivery, sender pid included.
        //
        // OTP: `dist.c case DOP_SEND_SENDER` (line 2518) -- same queue path as SEND; sender pid is
        // used for tracing only and is not surfaced to the receiver.
        // -----------------------------------------------------------------------
        DistMessage::SendSender { to, message, .. } => match etf_to_dream(&message, atom_table) {
            Ok(dream_msg) => {
                let target = to.clone();
                if table.send(&target, dream_msg) {
                    // Same wakeup rationale as SEND above.
                    table.pending_signal_wakeups.push(target.clone());
                    RouteOutcome::Delivered { to: target }
                } else {
                    RouteOutcome::Dropped
                }
            }
            Err(_) => RouteOutcome::Skipped {
                reason: "SEND_SENDER payload contains unsupported ETF shape at v0.3",
            },
        },

        // -----------------------------------------------------------------------
        // REG_SEND (op 6 / 16) -- deliver a message to a process registered
        // under a name.
        //
        // OTP: `dist.c case DOP_REG_SEND` -- looks up the registered name via
        // `erts_whereis_name`; delivers to the found pid via `erts_queue_message`.
        //
        // v0.3: registered-name lookup lives in `dreamvm-node::DreamNode`
        // (introduced at C2).  Inbound REG_SEND from a remote peer is handled by
        // `DreamNode::route_reg_send`; REG_SEND arriving here (via the low-level
        // `DistClient::poll_all` path without a node coordinator) falls through
        // with `Skipped`.  The integration test uses direct pid-targeted SEND.
        // -----------------------------------------------------------------------
        DistMessage::RegSend { .. } => RouteOutcome::Skipped {
            reason: "REG_SEND: registered-name lookup requires DreamNode coordinator (C2)",
        },

        // -----------------------------------------------------------------------
        // EXIT (op 3 / 13) -- deliver an exit signal to a local process.
        //
        // OTP: `dist.c case DOP_EXIT` (line 2747) -- `erts_proc_sig_send_exit`.
        // Signal model: `erl_proc_sig_queue.c` `ERTS_SIG_Q_OP_EXIT`.
        // -----------------------------------------------------------------------
        DistMessage::Exit {
            from, to, reason, ..
        } => {
            let exit_reason = etf_term_to_exit_reason(&reason, atom_table);
            push_exit_signal(table, &to, from, exit_reason)
        }

        // -----------------------------------------------------------------------
        // EXIT2 (op 8 / 18) -- same exit signal shape, different opcode.
        //
        // OTP: `dist.c case DOP_EXIT2` (line 2808) -- same signal path as EXIT.
        // -----------------------------------------------------------------------
        DistMessage::Exit2 {
            from, to, reason, ..
        } => {
            let exit_reason = etf_term_to_exit_reason(&reason, atom_table);
            push_exit_signal(table, &to, from, exit_reason)
        }

        // -----------------------------------------------------------------------
        // PAYLOAD_EXIT (op 24 / 25) -- exit with payload (DFLAG_EXIT_PAYLOAD).
        //
        // OTP: `dist.c:2621-2640` -- identical semantic to EXIT; payload variant
        // is a wire-format optimisation.
        // -----------------------------------------------------------------------
        DistMessage::PayloadExit {
            from, to, reason, ..
        } => {
            let exit_reason = etf_term_to_exit_reason(&reason, atom_table);
            push_exit_signal(table, &to, from, exit_reason)
        }

        // -----------------------------------------------------------------------
        // PAYLOAD_EXIT2 (op 26 / 27) -- payload exit2 variant.
        // -----------------------------------------------------------------------
        DistMessage::PayloadExit2 {
            from, to, reason, ..
        } => {
            let exit_reason = etf_term_to_exit_reason(&reason, atom_table);
            push_exit_signal(table, &to, from, exit_reason)
        }

        // -----------------------------------------------------------------------
        // LINK (op 1) -- establish a link from a remote process to a local one.
        //
        // OTP: `dist.c case DOP_LINK` (line 2223) -- `erts_proc_sig_send_link`.
        // The link is recorded in the local process's signal queue as
        // `Signal::Link`; the signal-drain loop inserts `from` into `links`.
        // -----------------------------------------------------------------------
        DistMessage::Link { from, to } => {
            let from_pid = DreamPid::new(from);
            let signal = Signal::Link { from: from_pid };
            push_signal_to(table, &to, signal)
        }

        // -----------------------------------------------------------------------
        // MONITOR_P (op 19) -- a remote process establishes a monitor on a local one.
        //
        // OTP: `dist.c case DOP_MONITOR_P` (line 2340) -- `erts_proc_sig_send_monitor`.
        // -----------------------------------------------------------------------
        DistMessage::MonitorP {
            from: _, ref_: _, ..
        } => {
            // `to` field is `MonitorTarget` (may be Pid or Name); at v0.3 we
            // only route to pid-targeted monitors.  Name-targeted defers to C2.
            RouteOutcome::Skipped {
                reason: "MONITOR_P routing requires registered-name table (deferred C2); \
                         signal push for pid-only target deferred with the full signal queue",
            }
            // NOTE: when the name table lands at C2, replace the Skipped above with:
            //   push_signal_to(table, &target_pid, signal)
        }

        // -----------------------------------------------------------------------
        // DEMONITOR_P (op 20) -- remove a monitor.
        //
        // OTP: `dist.c:2502-2518` -- remove the monitor entry from the target's
        // `monitors_in` table.
        // v0.3: deferred with the same registered-name lookup as MONITOR_P.
        // -----------------------------------------------------------------------
        DistMessage::DemonitorP { .. } => RouteOutcome::Skipped {
            reason: "DEMONITOR_P deferred with registered-name table (C2)",
        },

        // -----------------------------------------------------------------------
        // MONITOR_P_EXIT (op 21) -- a monitored remote process exited.
        //
        // OTP: `dist.c case DOP_MONITOR_P_EXIT` (line 2688) -- `erts_proc_sig_send_monitor_down`.
        // Delivers `Signal::Down` to the local monitoring process.
        // -----------------------------------------------------------------------
        DistMessage::MonitorPExit {
            from,
            to,
            ref_,
            reason,
        } => {
            let from_pid = match from {
                MonitorTarget::Pid(p) => p,
                MonitorTarget::Name(_) => {
                    return RouteOutcome::Skipped {
                        reason: "MONITOR_P_EXIT with name target: unreachable at v0.3 \
                                 (registered-name table deferred to C2)",
                    };
                }
            };
            match etf_to_dream(&reason, atom_table) {
                Ok(reason_term) => {
                    let signal = Signal::Down {
                        ref_id: ref_,
                        pid: DreamPid::new(from_pid),
                        reason: reason_term,
                    };
                    push_signal_to(table, &to, signal)
                }
                Err(_) => RouteOutcome::Skipped {
                    reason: "MONITOR_P_EXIT reason contains unsupported ETF shape at v0.3",
                },
            }
        }

        // -----------------------------------------------------------------------
        // PAYLOAD_MONITOR_P_EXIT (op 28) -- payload variant of MONITOR_P_EXIT.
        //
        // OTP: `dist.c case DOP_PAYLOAD_MONITOR_P_EXIT` (line 2687) -- same path as MONITOR_P_EXIT.
        // -----------------------------------------------------------------------
        DistMessage::PayloadMonitorPExit {
            from,
            to,
            ref_,
            reason,
        } => {
            let from_pid = match from {
                MonitorTarget::Pid(p) => p,
                MonitorTarget::Name(_) => {
                    return RouteOutcome::Skipped {
                        reason: "PAYLOAD_MONITOR_P_EXIT with name target: unreachable at v0.3 \
                                 (registered-name table deferred to C2)",
                    };
                }
            };
            match etf_to_dream(&reason, atom_table) {
                Ok(reason_term) => {
                    let signal = Signal::Down {
                        ref_id: ref_,
                        pid: DreamPid::new(from_pid),
                        reason: reason_term,
                    };
                    push_signal_to(table, &to, signal)
                }
                Err(_) => RouteOutcome::Skipped {
                    reason: "PAYLOAD_MONITOR_P_EXIT reason contains unsupported ETF shape at v0.3",
                },
            }
        }

        // -----------------------------------------------------------------------
        // UNLINK_ID (op 35) / UNLINK_ID_ACK (op 36) -- OTP-23 unlink protocol.
        //
        // OTP: `dist.c:2476-2499`.  At v0.3 DREAM accepts these from the peer
        // but does not maintain unlink sequence state; deferred to C2 when the
        // full bidirectional link table lands.
        // -----------------------------------------------------------------------
        DistMessage::UnlinkId { .. } | DistMessage::UnlinkIdAck { .. } => RouteOutcome::Skipped {
            reason: "UNLINK_ID / UNLINK_ID_ACK: full unlink protocol deferred to C2",
        },

        // -----------------------------------------------------------------------
        // GROUP_LEADER (op 7) -- update a process's group leader.
        //
        // v0.3: group leader tracking deferred; the control message is accepted
        // but has no effect.
        // -----------------------------------------------------------------------
        DistMessage::GroupLeader { .. } => RouteOutcome::Skipped {
            reason: "GROUP_LEADER: group-leader routing deferred to v0.4",
        },

        // -----------------------------------------------------------------------
        // SPAWN_REQUEST (ops 29/30) / SPAWN_REPLY (ops 31/32).
        //
        // Remote spawn deferred to v0.4 with the full distributed process model.
        // OTP: `dist.c:2791-2900`.
        // -----------------------------------------------------------------------
        DistMessage::SpawnRequest { .. } => RouteOutcome::Skipped {
            reason: "SPAWN_REQUEST: remote spawn deferred to v0.4",
        },

        DistMessage::SpawnReply { .. } => RouteOutcome::Skipped {
            reason: "SPAWN_REPLY: remote spawn deferred to v0.4",
        },

        // -----------------------------------------------------------------------
        // ALIAS_SEND (ops 33/34) -- send to a process alias (OTP-24+).
        //
        // v0.3: alias table deferred (noted in scope doc).
        // -----------------------------------------------------------------------
        DistMessage::AliasSend { .. } => RouteOutcome::Skipped {
            reason: "ALIAS_SEND: alias table deferred to v0.4",
        },

        // -----------------------------------------------------------------------
        // ALTACT_SIG_SEND (op 37) -- OTP-28 unified signal (DFLAG_ALTACT_SIG).
        //
        // Not advertised in v0.3 flags; included for completeness.
        // -----------------------------------------------------------------------
        DistMessage::AltactSigSend { .. } => RouteOutcome::Skipped {
            reason: "ALTACT_SIG_SEND: OTP-28 signal not supported at v0.3",
        },

        // Catch-all for future DistMessage variants added to erly-erldist.
        _ => RouteOutcome::Skipped {
            reason: "unrecognised DistMessage variant; update router.rs when erly-erldist adds new ops",
        },
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Convert an ETF term carrying an exit reason to `ExitReason`.
///
/// OTP representation: the atom `kill` from `erlang:exit(Pid, kill)` is
/// the designated kill signal; the atom `normal` is the normal-exit sentinel;
/// everything else is an abnormal reason.
///
/// OTP citation: `erl_proc_sig_queue.c::handle_exit_signal` (line 4633).
fn etf_term_to_exit_reason(reason: &erly_etf::Term, atom_table: &Arc<AtomTable>) -> ExitReason {
    use erly_etf::Term as EtfTerm;
    match reason {
        EtfTerm::Atom(a) if a.as_str() == "kill" => ExitReason::Kill,
        EtfTerm::Atom(a) if a.as_str() == "normal" => ExitReason::Normal,
        other => match etf_to_dream(other, atom_table) {
            Ok(t) => ExitReason::Abnormal(t),
            Err(_) => {
                // Fallback: unknown reason shape; treat as abnormal with the
                // atom `unknown_exit_reason`.
                let idx = atom_table
                    .intern("unknown_exit_reason")
                    .unwrap_or_else(|_| atom_table.intern("undefined").expect("atom table cap"));
                ExitReason::Abnormal(Term(Repr::Atom(idx)))
            }
        },
    }
}

/// Push an exit signal onto a local process's signal queue.
fn push_exit_signal(
    table: &mut ProcessTable,
    to: &ErlPid,
    from: ErlPid,
    reason: ExitReason,
) -> RouteOutcome {
    let from_dream = DreamPid::new(from);
    let signal = Signal::Exit {
        from: from_dream,
        reason,
        link_exit: false,
    };
    push_signal_to(table, to, signal)
}

/// Push a typed signal onto the signal queue of the process identified by `to`.
///
/// Returns `SignalPushed` on success, `Dropped` if the pid is not in the table.
fn push_signal_to(table: &mut ProcessTable, to: &ErlPid, signal: Signal) -> RouteOutcome {
    if let Some(proc) = table.get_mut(to) {
        proc.push_signal(signal);
        table.pending_signal_wakeups.push(to.clone());
        RouteOutcome::SignalPushed { to: to.clone() }
    } else {
        RouteOutcome::Dropped
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_process::{ProcessTable, signal_queue::Signal};
    use erly_erldist_tokio::DistMessage;
    use erly_etf::Term as EtfTerm;
    use erly_symbols::{Atom as ErlAtom, Pid as ErlPid, Ref as ErlRef};

    fn atom_table() -> Arc<AtomTable> {
        Arc::new(AtomTable::default())
    }

    fn process_table(at: &Arc<AtomTable>) -> ProcessTable {
        ProcessTable::new(Arc::clone(at))
    }

    fn make_erl_pid(name: &str) -> ErlPid {
        let node = name.parse::<ErlAtom>().unwrap();
        ErlPid::new(node, 1, 0, 0)
    }

    fn make_erl_ref(n: u32) -> ErlRef {
        let node = "nonode@nohost".parse::<ErlAtom>().unwrap();
        ErlRef::new(node, 0, &[n]).expect("valid ref")
    }

    fn spawn_pid(table: &mut ProcessTable) -> ErlPid {
        use dreamvm_process::SpawnOpts;
        table.spawn(SpawnOpts::default())
    }

    // -----------------------------------------------------------------------
    // SEND routing
    // -----------------------------------------------------------------------

    #[test]
    fn send_to_live_pid_delivers_message() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);

        let msg = Box::new(DistMessage::Send {
            to: pid.clone(),
            message: EtfTerm::Integer(42),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::Delivered { .. }));

        // Confirm message is in the mailbox.
        let proc = table.get(&pid).unwrap();
        assert_eq!(proc.mailbox.len(), 1);
    }

    #[test]
    fn send_to_dead_pid_is_dropped() {
        let at = atom_table();
        let mut table = process_table(&at);
        let dead_pid = make_erl_pid("nonode@nohost");

        let msg = Box::new(DistMessage::Send {
            to: dead_pid,
            message: EtfTerm::Integer(1),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::Dropped));
    }

    // -----------------------------------------------------------------------
    // EXIT signal routing
    // -----------------------------------------------------------------------

    #[test]
    fn exit_normal_pushes_signal() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from = make_erl_pid("sender@host");

        let msg = Box::new(DistMessage::Exit {
            from: from.clone(),
            to: pid.clone(),
            reason: EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap()),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::SignalPushed { .. }));

        let proc = table.get(&pid).unwrap();
        assert!(proc.has_pending_signals());
        // Signal wakeups recorded.
        assert!(!table.pending_signal_wakeups.is_empty());
    }

    #[test]
    fn exit_kill_pushes_kill_signal() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from = make_erl_pid("sender@host");

        let msg = Box::new(DistMessage::Exit {
            from: from.clone(),
            to: pid.clone(),
            reason: EtfTerm::Atom(ErlAtom::from_utf8(b"kill").unwrap()),
            trace_token: None,
        });

        route_message(msg, &mut table, &at);

        let proc = table.get_mut(&pid).unwrap();
        let sig = proc.next_signal().unwrap();
        assert!(matches!(
            sig,
            Signal::Exit {
                reason: ExitReason::Kill,
                ..
            }
        ));
    }

    #[test]
    fn exit_abnormal_pushes_abnormal_signal() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from = make_erl_pid("sender@host");

        let msg = Box::new(DistMessage::Exit {
            from,
            to: pid.clone(),
            reason: EtfTerm::Atom(ErlAtom::from_utf8(b"oops").unwrap()),
            trace_token: None,
        });

        route_message(msg, &mut table, &at);

        let proc = table.get_mut(&pid).unwrap();
        let sig = proc.next_signal().unwrap();
        assert!(matches!(
            sig,
            Signal::Exit {
                reason: ExitReason::Abnormal(_),
                ..
            }
        ));
    }

    // -----------------------------------------------------------------------
    // LINK signal routing
    // -----------------------------------------------------------------------

    #[test]
    fn link_pushes_link_signal() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from = make_erl_pid("remote@host");

        let msg = Box::new(DistMessage::Link {
            from: from.clone(),
            to: pid.clone(),
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::SignalPushed { .. }));

        let proc = table.get_mut(&pid).unwrap();
        let sig = proc.next_signal().unwrap();
        assert!(matches!(sig, Signal::Link { .. }));
    }

    // -----------------------------------------------------------------------
    // MONITOR_P_EXIT signal routing
    // -----------------------------------------------------------------------

    #[test]
    fn monitor_p_exit_pushes_down_signal() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from_pid = make_erl_pid("monitored@host");
        let ref_ = make_erl_ref(77);

        let msg = Box::new(DistMessage::MonitorPExit {
            from: MonitorTarget::Pid(from_pid.clone()),
            to: pid.clone(),
            ref_: ref_.clone(),
            reason: EtfTerm::Atom(ErlAtom::from_utf8(b"normal").unwrap()),
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::SignalPushed { .. }));

        let proc = table.get_mut(&pid).unwrap();
        let sig = proc.next_signal().unwrap();
        assert!(matches!(sig, Signal::Down { .. }));
    }

    // -----------------------------------------------------------------------
    // SEND wakeup propagation (must-fix 1 regression)
    // -----------------------------------------------------------------------

    /// Inbound SEND to a live pid must push the pid into
    /// `pending_signal_wakeups` so the scheduler can wake a parked process.
    ///
    /// Regression test for C2 fix-pass: SEND delivery previously deposited
    /// the message without recording a wakeup, leaving Waiting processes
    /// stranded.
    #[test]
    fn send_to_live_pid_populates_wakeup_vec() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);

        let msg = Box::new(DistMessage::Send {
            to: pid.clone(),
            message: EtfTerm::Integer(42),
            trace_token: None,
        });

        route_message(msg, &mut table, &at);

        assert!(
            !table.pending_signal_wakeups.is_empty(),
            "wakeup must be recorded after SEND delivery"
        );
        assert_eq!(
            table.pending_signal_wakeups[0], pid,
            "wakeup pid must be the delivery target"
        );
    }

    /// Inbound SEND_SENDER to a live pid must also populate `pending_signal_wakeups`.
    #[test]
    fn send_sender_to_live_pid_populates_wakeup_vec() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from = make_erl_pid("sender@host");

        let msg = Box::new(DistMessage::SendSender {
            from,
            to: pid.clone(),
            message: EtfTerm::Integer(7),
            trace_token: None,
        });

        route_message(msg, &mut table, &at);

        assert!(
            !table.pending_signal_wakeups.is_empty(),
            "wakeup must be recorded after SEND_SENDER delivery"
        );
        assert_eq!(
            table.pending_signal_wakeups[0], pid,
            "wakeup pid must be the delivery target"
        );
    }

    // -----------------------------------------------------------------------
    // SEND_SENDER routing
    // -----------------------------------------------------------------------

    #[test]
    fn send_sender_delivers_message() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from = make_erl_pid("sender@host");

        let msg = Box::new(DistMessage::SendSender {
            from: from.clone(),
            to: pid.clone(),
            message: EtfTerm::Integer(99),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::Delivered { .. }));

        let proc = table.get(&pid).unwrap();
        assert_eq!(proc.mailbox.len(), 1);
    }

    // -----------------------------------------------------------------------
    // Skipped / deferred paths
    // -----------------------------------------------------------------------

    #[test]
    fn reg_send_is_skipped() {
        let at = atom_table();
        let mut table = process_table(&at);
        let from = make_erl_pid("sender@host");
        let to_name = ErlAtom::from_utf8(b"shell").unwrap();

        let msg = Box::new(DistMessage::RegSend {
            from,
            to_name,
            message: EtfTerm::Nil,
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::Skipped { .. }));
    }

    #[test]
    fn payload_exit_pushes_signal() {
        let at = atom_table();
        let mut table = process_table(&at);
        let pid = spawn_pid(&mut table);
        let from = make_erl_pid("remote@host");

        let msg = Box::new(DistMessage::PayloadExit {
            from: from.clone(),
            to: pid.clone(),
            reason: EtfTerm::Atom(ErlAtom::from_utf8(b"crash").unwrap()),
            trace_token: None,
        });

        let outcome = route_message(msg, &mut table, &at);
        assert!(matches!(outcome, RouteOutcome::SignalPushed { .. }));
    }
}
