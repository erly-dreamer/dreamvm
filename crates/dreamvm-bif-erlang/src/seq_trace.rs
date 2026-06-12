//! `erlang:seq_trace/2`, `seq_trace_print/{1,2}`, `seq_trace_info/1` BIFs.
//!
//! BEAM's sequential-trace (seq_trace) facility tags messages with a per-
//! process token; tagged messages cause trace events to fire on send,
//! receive, and print. Subsystems like `dbg` and OTP system-event capture
//! depend on the API surface being defined.
//!
//! DREAM stores the token on `ProcessFlags::seq_trace_token`. Local-node
//! propagation across send/receive is wired at v0.6: when a process with
//! an active token sends a message, the token (with incremented serial) is
//! embedded in the message envelope; the receiver installs it on
//! `remove_message`. `seq_trace_info/1` reads back the stored values
//! BEAM-faithfully, and `seq_trace_print/{1,2}` returns `false` when no
//! token is set (matching OTP's behaviour for an inactive print flag).
//!
//! Cross-node propagation is wired (observability O6): a remote send carries
//! the token as the trailing 5-tuple `{Flags, Label, Serial, Sender, LastCnt}`
//! on the dist `_TT` opcodes (`DOP_SEND_TT` / `DOP_REG_SEND_TT` /
//! `DOP_SEND_SENDER_TT` / `DOP_EXIT_TT`), encoded via
//! `SeqTraceToken::to_dist_term` and decoded via
//! `SeqTraceToken::try_from_dist_term` (see `dreamvm-distribution`). OTP's
//! standalone `DOP_SEQ_TRACE_TOKEN` op 6 is unused in the modern protocol; the
//! `_TT`-opcode carrier is the BEAM-faithful mechanism. What remains unbuilt is
//! the `seq_trace` *event* surface (`{seq_trace, Label, {send|receive|print,
//! ...}}` messages to a system seq tracer) -- absent local and cross-node alike.
//!
//! OTP source:
//! - `erts/preloaded/src/erlang.erl::seq_trace/2`, `seq_trace_print/1,2`,
//!   `seq_trace_info/1` (exports + specs around lines 502 / 6042 / 8784).
//! - `erts/emulator/beam/bif.c::seq_trace_2` + `seq_trace_info_1`.

use dreamvm_error::Exception;
use dreamvm_process::{ProcessTable, SeqTraceToken};
use dreamvm_term::{Pid, ReprView, Term};
use erly_symbols::Atom;

use dreamvm_bif_macro::bif;

fn atom(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

fn nil() -> Term {
    Term::nil()
}

fn bool_term(b: bool) -> Term {
    atom(if b { "true" } else { "false" })
}

/// Read `b` from a Term: accepts the atoms `true` / `false`. Returns None
/// on non-boolean input.
fn term_to_bool(t: &Term) -> Option<bool> {
    match t.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// Read integer label from a Term: accepts `Int`. Non-integer labels are
/// accepted by OTP but stored as the canonical-shape default 0 here so the
/// internal field can stay `i64` (v0.6 simplification noted in scope doc).
fn term_to_label(t: &Term) -> i64 {
    match t.view() {
        ReprView::Int(n) => n,
        _ => 0,
    }
}

/// Encode a `serial` value as `{Prev, Curr}` tuple.
fn serial_tuple(prev: i64, curr: i64) -> Term {
    Term::tuple(vec![Term::int(prev), Term::int(curr)])
}

/// `erlang:seq_trace/2(Component, Val)` -- set a seq_trace token component
/// and return the prior value.
///
/// Returns:
///   * `bool()` for the 6 flag components (send/receive/print/timestamp/
///     monotonic_timestamp/strict_monotonic_timestamp).
///   * `term()` (the prior label) for `label`.
///   * `{NonNegInt, NonNegInt}` for `serial`.
///   * `[]` when the component was previously unset (no token at all).
///
/// OTP source: `bif.c::seq_trace_2`.
#[bif(
    module = "erlang",
    name = "seq_trace",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_seq_trace_2(
    caller: &Pid,
    component: Term,
    value: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let comp_str = match component.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let pid = caller.inner().clone();
    let Some(proc) = table.get_mut(&pid) else {
        return Err(Exception::badarg_no_interner());
    };
    let had_token = proc.flags.seq_trace_token.is_some();
    let token = proc
        .flags
        .seq_trace_token
        .get_or_insert_with(SeqTraceToken::default);

    let prior: Term = match comp_str.as_str() {
        "label" => {
            let prev = if had_token {
                Term::int(token.label)
            } else {
                nil()
            };
            token.label = term_to_label(&value);
            prev
        }
        "serial" => {
            let prev = if had_token {
                serial_tuple(token.serial_prev, token.serial_curr)
            } else {
                nil()
            };
            match value.view() {
                ReprView::Tuple(elems) if elems.len() == 2 => {
                    if let (ReprView::Int(p), ReprView::Int(c)) = (elems[0].view(), elems[1].view())
                    {
                        token.serial_prev = p;
                        token.serial_curr = c;
                    } else {
                        return Err(Exception::badarg_no_interner());
                    }
                }
                _ => return Err(Exception::badarg_no_interner()),
            }
            prev
        }
        "send" => {
            let Some(v) = term_to_bool(&value) else {
                return Err(Exception::badarg_no_interner());
            };
            let prev = if had_token {
                bool_term(token.send)
            } else {
                nil()
            };
            token.send = v;
            prev
        }
        "receive" => {
            let Some(v) = term_to_bool(&value) else {
                return Err(Exception::badarg_no_interner());
            };
            let prev = if had_token {
                bool_term(token.recv)
            } else {
                nil()
            };
            token.recv = v;
            prev
        }
        "print" => {
            let Some(v) = term_to_bool(&value) else {
                return Err(Exception::badarg_no_interner());
            };
            let prev = if had_token {
                bool_term(token.print)
            } else {
                nil()
            };
            token.print = v;
            prev
        }
        "timestamp" => {
            let Some(v) = term_to_bool(&value) else {
                return Err(Exception::badarg_no_interner());
            };
            let prev = if had_token {
                bool_term(token.timestamp)
            } else {
                nil()
            };
            token.timestamp = v;
            prev
        }
        "monotonic_timestamp" => {
            let Some(v) = term_to_bool(&value) else {
                return Err(Exception::badarg_no_interner());
            };
            let prev = if had_token {
                bool_term(token.monotonic_timestamp)
            } else {
                nil()
            };
            token.monotonic_timestamp = v;
            prev
        }
        "strict_monotonic_timestamp" => {
            let Some(v) = term_to_bool(&value) else {
                return Err(Exception::badarg_no_interner());
            };
            let prev = if had_token {
                bool_term(token.strict_monotonic_timestamp)
            } else {
                nil()
            };
            token.strict_monotonic_timestamp = v;
            prev
        }
        _ => return Err(Exception::badarg_no_interner()),
    };

    Ok(prior)
}

/// `erlang:seq_trace_info/1(What)` -- read a single seq_trace token
/// component for the calling process. Returns `{What, Value}` when a token
/// is set, or `[]` when none is set.
///
/// OTP source: `bif.c::seq_trace_info_1`.
#[bif(
    module = "erlang",
    name = "seq_trace_info",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_seq_trace_info_1(
    caller: &Pid,
    what: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let what_str = match what.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let pid = caller.inner().clone();
    let Some(proc) = table.get(&pid) else {
        return Err(Exception::badarg_no_interner());
    };

    let Some(token) = proc.flags.seq_trace_token.as_ref() else {
        // No token set -- return [] per OTP.
        return Ok(nil());
    };

    let value: Term = match what_str.as_str() {
        "label" => Term::int(token.label),
        "serial" => serial_tuple(token.serial_prev, token.serial_curr),
        "send" => bool_term(token.send),
        "receive" => bool_term(token.recv),
        "print" => bool_term(token.print),
        "timestamp" => bool_term(token.timestamp),
        "monotonic_timestamp" => bool_term(token.monotonic_timestamp),
        "strict_monotonic_timestamp" => bool_term(token.strict_monotonic_timestamp),
        _ => return Err(Exception::badarg_no_interner()),
    };

    Ok(Term::tuple(vec![what, value]))
}

/// `erlang:seq_trace_print/1(Term)` -- emit a print event with `Term` to
/// the seq_trace destination. Returns `true` if any print was emitted,
/// `false` if the calling process has no token or the print flag is off.
///
/// At v0.6 the destination wiring is not implemented; the return tracks
/// whether the print *would* have fired (token set + print flag enabled).
///
/// OTP source: `bif.c::seq_trace_print_1`.
#[bif(
    module = "erlang",
    name = "seq_trace_print",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_seq_trace_print_1(
    caller: &Pid,
    _term: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let pid = caller.inner().clone();
    let would_fire = table
        .get(&pid)
        .and_then(|p| p.flags.seq_trace_token.as_ref())
        .is_some_and(|t| t.print);
    Ok(bool_term(would_fire))
}

/// `erlang:seq_trace_print/2(Label, Term)` -- only emit if the calling
/// process's seq_trace label matches `Label`. Same fire-tracking semantics
/// as `/1`.
///
/// OTP source: `bif.c::seq_trace_print_2`.
#[bif(
    module = "erlang",
    name = "seq_trace_print",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_seq_trace_print_2(
    caller: &Pid,
    label: Term,
    _term: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let label_val = match label.view() {
        ReprView::Int(n) => n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let pid = caller.inner().clone();
    let would_fire = table
        .get(&pid)
        .and_then(|p| p.flags.seq_trace_token.as_ref())
        .is_some_and(|t| t.print && t.label == label_val);
    Ok(bool_term(would_fire))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_process::SpawnOpts;
    use std::sync::Arc;

    fn setup() -> (ProcessTable, erly_symbols::Pid) {
        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atom_table);
        let pid = table.spawn(SpawnOpts::default());
        (table, pid)
    }

    #[test]
    fn seq_trace_info_returns_nil_when_no_token() {
        let (mut table, pid) = setup();
        let res = bif_seq_trace_info_1_inner(&Pid::new(pid), atom("send"), &mut table).unwrap();
        assert!(matches!(res.view(), ReprView::Nil));
    }

    #[test]
    fn seq_trace_set_label_then_read_back() {
        let (mut table, pid) = setup();
        let caller = Pid::new(pid);
        let prev =
            bif_seq_trace_2_inner(&caller, atom("label"), Term::int(42), &mut table).unwrap();
        // Previously no token, so [] is returned.
        assert!(matches!(prev.view(), ReprView::Nil));
        let info = bif_seq_trace_info_1_inner(&caller, atom("label"), &mut table).unwrap();
        match info.view() {
            ReprView::Tuple(elems) => {
                assert_eq!(elems.len(), 2);
                assert!(matches!(elems[1].view(), ReprView::Int(42)));
            }
            _ => panic!("expected {{label, 42}}"),
        }
    }

    #[test]
    fn seq_trace_set_send_then_print_fires() {
        let (mut table, pid) = setup();
        let caller = Pid::new(pid);
        // No print flag set yet -- seq_trace_print/1 must return false.
        let fires = bif_seq_trace_print_1_inner(&caller, atom("anything"), &mut table).unwrap();
        assert!(matches!(fires.view(), ReprView::Atom(a) if a.atom().as_str() == "false"));
        bif_seq_trace_2_inner(&caller, atom("print"), atom("true"), &mut table).unwrap();
        let fires = bif_seq_trace_print_1_inner(&caller, atom("anything"), &mut table).unwrap();
        assert!(matches!(fires.view(), ReprView::Atom(a) if a.atom().as_str() == "true"));
    }

    #[test]
    fn seq_trace_serial_round_trip() {
        let (mut table, pid) = setup();
        let caller = Pid::new(pid);
        let serial = serial_tuple(0, 7);
        bif_seq_trace_2_inner(&caller, atom("serial"), serial, &mut table).unwrap();
        let info = bif_seq_trace_info_1_inner(&caller, atom("serial"), &mut table).unwrap();
        match info.view() {
            ReprView::Tuple(outer) => {
                assert_eq!(outer.len(), 2);
                match outer[1].view() {
                    ReprView::Tuple(inner) => {
                        assert_eq!(inner.len(), 2);
                        assert!(matches!(inner[0].view(), ReprView::Int(0)));
                        assert!(matches!(inner[1].view(), ReprView::Int(7)));
                    }
                    _ => panic!("inner tuple"),
                }
            }
            _ => panic!("outer tuple"),
        }
    }

    #[test]
    fn seq_trace_unknown_component_returns_badarg() {
        let (mut table, pid) = setup();
        let caller = Pid::new(pid);
        let res = bif_seq_trace_2_inner(&caller, atom("nope"), atom("true"), &mut table);
        assert!(res.is_err());
    }

    #[test]
    fn seq_trace_print_2_requires_matching_label() {
        let (mut table, pid) = setup();
        let caller = Pid::new(pid);
        bif_seq_trace_2_inner(&caller, atom("label"), Term::int(7), &mut table).unwrap();
        bif_seq_trace_2_inner(&caller, atom("print"), atom("true"), &mut table).unwrap();
        // Mismatched label -> false.
        let res = bif_seq_trace_print_2_inner(&caller, Term::int(99), nil(), &mut table).unwrap();
        assert!(matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "false"));
        // Matching label -> true.
        let res = bif_seq_trace_print_2_inner(&caller, Term::int(7), nil(), &mut table).unwrap();
        assert!(matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "true"));
    }

    // -----------------------------------------------------------------------
    // Token propagation -- send path
    //
    // These tests exercise the table-level token embedding in
    // `ProcessTable::deliver_send`. The receive-side installation
    // (`op_remove_message` calling `pop_mailbox_token` +
    // `apply_inbound_seq_trace_token`) is exercised at the interpreter level
    // via the seq_trace integration tests in `dreamvm-sched`.
    //
    // OTP source: `erl_message.c:739` (send side), `msg_instrs.tab:179`
    // (receive side).
    // -----------------------------------------------------------------------

    #[test]
    fn send_with_token_embeds_token_in_message_slot() {
        // Sender A sets label=42, sends to receiver B. The message in B's
        // mailbox_tokens queue must carry the token with label=42.
        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());

        let sender = Pid::new(sender_pid.clone());

        // Set label=42 on sender.
        bif_seq_trace_2_inner(&sender, atom("label"), Term::int(42), &mut table).unwrap();

        // Send a message from sender to receiver.
        let msg = Term::int(99);
        let to = Term::pid(dreamvm_term::Pid::new(recvr_pid.clone()));
        table
            .deliver_send(&sender_pid, &to, msg, false)
            .expect("deliver_send");

        // Inspect the receiver's mailbox_tokens queue.
        let recv_proc = table.get_mut(&recvr_pid).expect("recv exists");
        assert_eq!(recv_proc.mailbox.len(), 1, "receiver must have one message");
        let token = recv_proc
            .mailbox_tokens
            .front()
            .cloned()
            .flatten()
            .expect("token must be Some");
        assert_eq!(token.label, 42, "embedded token must carry sender's label");
        // OTP: serial_prev = old serial_curr (0), serial_curr = 1 (incremented).
        assert_eq!(
            token.serial_prev, 0,
            "serial_prev must be 0 (pre-send value)"
        );
        assert_eq!(
            token.serial_curr, 1,
            "serial_curr must be 1 after first send"
        );
    }

    #[test]
    fn sender_serial_increments_on_each_send() {
        // Send twice from the same sender. The serial embedded in the second
        // message must be 2; the sender's own serial advances each time.
        //
        // OTP: `seq_trace_update_serial` increments `seq_trace_clock` on
        // every send (`erl_trace.c:936`).
        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());

        let sender = Pid::new(sender_pid.clone());
        let to = Term::pid(dreamvm_term::Pid::new(recvr_pid.clone()));

        bif_seq_trace_2_inner(&sender, atom("label"), Term::int(7), &mut table).unwrap();

        // First send.
        table
            .deliver_send(&sender_pid, &to, Term::int(1), false)
            .unwrap();
        // Second send.
        table
            .deliver_send(&sender_pid, &to, Term::int(2), false)
            .unwrap();

        let recv_proc = table.get_mut(&recvr_pid).expect("recv exists");
        assert_eq!(recv_proc.mailbox.len(), 2);

        let tok1 = recv_proc.mailbox_tokens[0].as_ref().expect("msg1 token");
        let tok2 = recv_proc.mailbox_tokens[1].as_ref().expect("msg2 token");

        assert_eq!(tok1.serial_curr, 1, "first msg serial_curr=1");
        assert_eq!(tok1.serial_prev, 0, "first msg serial_prev=0");
        assert_eq!(tok2.serial_curr, 2, "second msg serial_curr=2");
        assert_eq!(tok2.serial_prev, 1, "second msg serial_prev=1");
    }

    #[test]
    fn receive_side_installs_token_on_process() {
        // Simulate the receive path by manually calling the two methods that
        // `op_remove_message` calls: `mailbox.consume_current()` +
        // `pop_mailbox_token()` + `apply_inbound_seq_trace_token()`.
        //
        // Verifies that after consuming the message the receiver has a token
        // with the sender's label and that its serial counters are updated per
        // OTP `msg_instrs.tab:195-199`.
        //
        // OTP source: `emu/msg_instrs.tab:179-199`.
        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());

        let sender = Pid::new(sender_pid.clone());
        let to = Term::pid(dreamvm_term::Pid::new(recvr_pid.clone()));

        bif_seq_trace_2_inner(&sender, atom("label"), Term::int(55), &mut table).unwrap();
        table
            .deliver_send(&sender_pid, &to, Term::int(0), false)
            .unwrap();

        // Simulate op_remove_message on the receiver.
        let recv_proc = table.get_mut(&recvr_pid).expect("recv exists");
        recv_proc.mailbox.consume_current();
        let inbound = recv_proc.pop_mailbox_token();
        assert!(inbound.is_some(), "inbound token must be Some");
        recv_proc.apply_inbound_seq_trace_token(inbound.unwrap());

        // Verify receiver's seq_trace_token was installed.
        let tok = recv_proc
            .flags
            .seq_trace_token
            .as_ref()
            .expect("receiver must have a token after receive");

        assert_eq!(tok.label, 55, "receiver token carries sender label");
        // OTP msg_instrs.tab:195: lastcnt <- serial_curr of the arriving token
        // (which was 1 after the sender's first send).
        // In DREAM: serial_prev = arriving_serial (1), serial_curr stays >= 1.
        assert_eq!(tok.serial_prev, 1, "serial_prev set to arriving serial");
        assert!(tok.serial_curr >= 1, "serial_curr at least 1");
    }

    #[test]
    fn abc_chain_serial_increments() {
        // A -> B -> C chain: B receives from A (gets token), then sends to C.
        // C's message should have serial=2 (A's send was serial=1, B's serial
        // is advanced to 2 when it sends to C).
        //
        // OTP: each process's `seq_trace_clock` increments independently on
        // every send (`erl_trace.c:937`).
        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atom_table);
        let a_pid = table.spawn(SpawnOpts::default());
        let b_pid = table.spawn(SpawnOpts::default());
        let c_pid = table.spawn(SpawnOpts::default());

        let a = Pid::new(a_pid.clone());
        let to_b = Term::pid(dreamvm_term::Pid::new(b_pid.clone()));
        let to_c = Term::pid(dreamvm_term::Pid::new(c_pid.clone()));

        // A sets label=99 and sends to B (A's send: serial 0->1).
        bif_seq_trace_2_inner(&a, atom("label"), Term::int(99), &mut table).unwrap();
        table
            .deliver_send(&a_pid, &to_b, Term::int(1), false)
            .unwrap();

        // B receives the message: install A's token (serial_curr=1).
        {
            let b_proc = table.get_mut(&b_pid).expect("B exists");
            b_proc.mailbox.consume_current();
            let tok = b_proc.pop_mailbox_token().expect("B has token");
            b_proc.apply_inbound_seq_trace_token(tok);
            // B now has serial_curr=1, serial_prev=1.
            let b_tok = b_proc.flags.seq_trace_token.as_ref().unwrap();
            assert_eq!(b_tok.serial_curr, 1, "B's serial_curr after receive");
        }

        // B sends to C (B's send: serial 1->2).
        table
            .deliver_send(&b_pid, &to_c, Term::int(2), false)
            .unwrap();

        // C's mailbox_tokens must have serial_curr=2.
        let c_proc = table.get_mut(&c_pid).expect("C exists");
        let c_tok = c_proc
            .mailbox_tokens
            .front()
            .cloned()
            .flatten()
            .expect("C has token");
        assert_eq!(c_tok.label, 99, "token label propagates through the chain");
        assert_eq!(c_tok.serial_curr, 2, "C's message has serial=2");
        assert_eq!(
            c_tok.serial_prev, 1,
            "C's message serial_prev=1 (B's pre-send)"
        );
    }

    #[test]
    fn send_without_token_leaves_none_in_slot() {
        // A process with no seq_trace token sends a message. The receiver's
        // mailbox_tokens slot must be None (no token attached).
        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());

        let to = Term::pid(dreamvm_term::Pid::new(recvr_pid.clone()));
        table
            .deliver_send(&sender_pid, &to, Term::int(42), false)
            .unwrap();

        let recv_proc = table.get_mut(&recvr_pid).expect("recv exists");
        let slot = recv_proc.mailbox_tokens.front().cloned();
        // Slot exists but contains None (no token on this message).
        assert_eq!(slot, Some(None), "untokenised send must produce None slot");
    }
}
