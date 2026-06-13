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
use erly_symbols::{Atom, Pid as ErlPid};

use dreamvm_bif_macro::bif;

use crate::vm_registries::current_or_fallback;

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
    term: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let pid = caller.inner().clone();
    Ok(bool_term(do_seq_trace_print(table, &pid, None, term)))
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
    term: Term,
    table: &mut ProcessTable,
) -> Result<Term, Exception> {
    let label_val = match label.view() {
        ReprView::Int(n) => n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let pid = caller.inner().clone();
    Ok(bool_term(do_seq_trace_print(
        table,
        &pid,
        Some(label_val),
        term,
    )))
}

/// Shared body for `seq_trace_print/{1,2}`: advance the caller's serial, emit a
/// PRINT event to the system seq tracer, and return whether the print fired.
///
/// `match_label` is `None` for the `/1` form (always fires when the token's
/// `print` flag is set) and `Some(L)` for `/2` (fires only when the token's
/// label equals `L`).
///
/// OTP source: `bif.c::seq_trace_print_1` / `seq_trace_print_2` -- both do
/// `if (have_no_seqtrace(token)) return false;` then (for `/2`) the label
/// check, then `seq_trace_update_serial(p)` + `seq_trace_output(token, Msg,
/// SEQ_TRACE_PRINT, NIL, p)`, returning `true`.
fn do_seq_trace_print(
    table: &mut ProcessTable,
    pid: &ErlPid,
    match_label: Option<i64>,
    msg: Term,
) -> bool {
    // Snapshot whether the print would fire and advance the serial in one
    // borrow, then emit with the (cloned) updated token.
    let token = {
        let Some(proc) = table.get_mut(pid) else {
            return false;
        };
        let Some(token) = proc.flags.seq_trace_token.as_mut() else {
            // No token -> have_no_seqtrace -> false (OTP).
            return false;
        };
        if !token.print {
            return false;
        }
        if let Some(want) = match_label
            && token.label != want
        {
            return false;
        }
        // OTP: `seq_trace_update_serial(p)` runs before `seq_trace_output`.
        // It also stamps the caller as the token's sender.
        token.update_serial_for_send(&Pid::new(pid.clone()));
        token.clone()
    };
    // OTP passes NIL as the receiver for a PRINT event.
    emit_seq_trace_event(
        table,
        SeqTraceType::Print,
        &token,
        Term::pid(Pid::new(pid.clone())),
        nil(),
        msg,
    );
    true
}

// ===========================================================================
// seq_trace EVENT surface -- system seq tracer registry + event builder
// ===========================================================================
//
// The token machinery above (set/get/serial/label, send -> mailbox -> receive
// propagation, cross-node `_TT` carrier) threads a token through messages but
// emits no *events*. This section adds the event surface: a node-global system
// seq tracer plus the `{seq_trace, Label, {Type, {Lastcnt, Serial}, Sender,
// Receiver, Msg} [, Timestamp]}` messages OTP delivers to it on send, receive,
// and print.
//
// OTP source: `erl_trace.c::seq_trace_output_generic` (~line 968) builds the
// 5-tuple Info `{Type, {Lastcnt, Serial}, Sender, Receiver, Msg}` and wraps it
// as `{seq_trace, Label, Info [, Timestamp]}`; `erts_get_system_seq_tracer` /
// `erts_set_system_seq_tracer` (`erl_trace.c:449-490`) own the VM-global tracer.

/// The kind of seq_trace event being emitted -- selects the type atom (`send`
/// / `receive` / `print`) and gates on the matching token flag (the token's
/// `send` / `recv` / `print` boolean).
///
/// OTP: `SEQ_TRACE_SEND` / `SEQ_TRACE_RECEIVE` / `SEQ_TRACE_PRINT` in
/// `erl_trace.c::seq_trace_output_generic`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqTraceType {
    /// A token-carrying message was sent (gated on the token's `send` flag).
    Send,
    /// A token-carrying message was received (gated on the token's `recv` flag).
    Receive,
    /// `seq_trace:print/{1,2}` fired (gated on the token's `print` flag).
    Print,
}

impl SeqTraceType {
    /// The OTP type atom name (`send` / `receive` / `print`).
    fn atom_name(self) -> &'static str {
        match self {
            SeqTraceType::Send => "send",
            SeqTraceType::Receive => "receive",
            SeqTraceType::Print => "print",
        }
    }

    /// Whether this event type is enabled on `token` (the matching flag bit).
    fn enabled_on(self, token: &SeqTraceToken) -> bool {
        match self {
            SeqTraceType::Send => token.send,
            SeqTraceType::Receive => token.recv,
            SeqTraceType::Print => token.print,
        }
    }
}

/// Install `tracer` as the node-global system seq tracer (or clear it with
/// `None`), returning the prior value.
///
/// Routed to by `erlang:system_flag(sequential_tracer, Pid | false)`, which is
/// what `seq_trace:set_system_tracer/1` calls.
///
/// OTP source: `erl_trace.c::erts_set_system_seq_tracer` (line 449).
pub fn set_system_seq_tracer(tracer: Option<ErlPid>) -> Option<ErlPid> {
    let vm = current_or_fallback();
    let mut slot = vm.system_seq_tracer.write().unwrap();
    std::mem::replace(&mut *slot, tracer)
}

/// Read the node-global system seq tracer, or `None` when unset.
///
/// Routed to by `erlang:system_info(sequential_tracer)`, which is what
/// `seq_trace:get_system_tracer/0` calls (it expects `false` for `None`).
///
/// OTP source: `erl_trace.c::erts_get_system_seq_tracer` (line 476).
pub fn get_system_seq_tracer() -> Option<ErlPid> {
    let vm = current_or_fallback();
    vm.system_seq_tracer.read().unwrap().clone()
}

/// Map the token's timestamp flags to the trace-flags TS-type the shared
/// `timestamp_term` builder understands.
///
/// The three forms are mutually exclusive; `now` (`timestamp`) wins, then
/// strict-monotonic, then monotonic -- the same precedence
/// `SeqTraceToken::to_dist_term` encodes. Returns `0` when no TS flag is set
/// (the event stays the 3-element `{seq_trace, Label, Info}` shape).
fn token_ts_type(token: &SeqTraceToken) -> u32 {
    use dreamvm_trace::flags as trace_flags;
    if token.timestamp {
        trace_flags::TRACE_TS_NOW
    } else if token.strict_monotonic_timestamp {
        trace_flags::TRACE_TS_STRICT_MONOTONIC
    } else if token.monotonic_timestamp {
        trace_flags::TRACE_TS_MONOTONIC
    } else {
        0
    }
}

/// Build the seq_trace event message for `token`:
///
/// `{seq_trace, Label, {Type, {Lastcnt, Serial}, Sender, Receiver, Msg} [, Timestamp]}`
///
/// `sender` / `receiver` are the term forms (a pid, a registered-name atom, or
/// `[]` for the print event's unused receiver slot). The optional trailing
/// timestamp is appended when a TS flag is set on the token.
///
/// OTP source: `erl_trace.c::seq_trace_output_generic` -- builds
/// `lastcnt_serial = TUPLE2(LASTCNT, SERIAL)` then
/// `mess = TUPLE5(type_atom, lastcnt_serial, SENDER, receiver, msg)` and wraps
/// it `{seq_trace, Label, mess [, Timestamp]}`.
fn build_seq_trace_event(
    ty: SeqTraceType,
    token: &SeqTraceToken,
    sender: Term,
    receiver: Term,
    msg: Term,
) -> Term {
    // `{Lastcnt, Serial}` -- OTP's `SEQ_TRACE_T_LASTCNT` is our `serial_prev`,
    // `SEQ_TRACE_T_SERIAL` our `serial_curr`.
    let lastcnt_serial = serial_tuple(token.serial_prev, token.serial_curr);
    let info = Term::tuple(vec![
        atom(ty.atom_name()),
        lastcnt_serial,
        sender,
        receiver,
        msg,
    ]);
    let mut elems = vec![atom("seq_trace"), Term::int(token.label), info];
    if let Some(ts) = dreamvm_trace::message::timestamp_term(token_ts_type(token)) {
        elems.push(ts);
    }
    Term::tuple(elems)
}

/// Emit a seq_trace event to the system seq tracer, if one is set and the
/// event type is enabled on `token`.
///
/// This is the single chokepoint behind the `emit_seq_trace_send` /
/// `_receive` / `_print` helpers. The event is delivered with
/// `deliver_external` so a tracer parked in `receive` is woken.
///
/// OTP source: `erl_trace.c::seq_trace_output_generic` -- early-returns when
/// the system tracer is NIL or the type flag is clear, then
/// `send_to_tracer_nif_raw` delivers the message.
fn emit_seq_trace_event(
    table: &mut ProcessTable,
    ty: SeqTraceType,
    token: &SeqTraceToken,
    sender: Term,
    receiver: Term,
    msg: Term,
) {
    if !ty.enabled_on(token) {
        return;
    }
    let Some(tracer) = get_system_seq_tracer() else {
        return;
    };
    let event = build_seq_trace_event(ty, token, sender, receiver, msg);
    table.deliver_external(&tracer, event);
}

/// Emit a `{seq_trace, Label, {send, {Lastcnt, Serial}, Sender, Receiver, Msg}}`
/// event for a token-carrying send.
///
/// Called from the interpreter's send dispatch (`op_send`) and the
/// `erlang:send/2,3` BIF AFTER `ProcessTable::deliver_send` has updated the
/// sender's serial -- so `token` already carries the post-increment
/// `{serial_prev, serial_curr}` OTP's event reports.
///
/// `sender` is the sending pid; `receiver` is the send target term (a pid or a
/// registered-name atom -- OTP passes the resolved receiver). No-op unless the
/// system seq tracer is set and the token's `send` flag is on.
///
/// OTP source: `bif.c::do_send` -> `seq_trace_update_serial` then
/// `seq_trace_output(token, msg, SEQ_TRACE_SEND, receiver, p)`.
pub fn emit_seq_trace_send(
    table: &mut ProcessTable,
    token: &SeqTraceToken,
    sender: &ErlPid,
    receiver: Term,
    msg: Term,
) {
    emit_seq_trace_event(
        table,
        SeqTraceType::Send,
        token,
        Term::pid(Pid::new(sender.clone())),
        receiver,
        msg,
    );
}

/// Emit a `{seq_trace, Label, {receive, {Lastcnt, Serial}, Sender, Receiver, Msg}}`
/// event for a token-carrying receive.
///
/// Called from `op_remove_message` AFTER `apply_inbound_seq_trace_token`
/// installs the arrived token on the receiver -- so `token` carries the
/// installed `{serial_prev, serial_curr}`.
///
/// The `Sender` slot is the token's `SEQ_TRACE_TOKEN_SENDER` (stamped at send
/// time, carried across the dist wire), or `undefined` for a token that never
/// recorded a sender. `receiver` is the receiving pid. No-op unless the system
/// seq tracer is set and the token's `receive` flag is on.
///
/// OTP source: `msg_instrs.tab::remove_message` ->
/// `seq_trace_output(token, msg, SEQ_TRACE_RECEIVE, c_p->common.id, c_p)`.
pub fn emit_seq_trace_receive(
    table: &mut ProcessTable,
    token: &SeqTraceToken,
    receiver: &ErlPid,
    msg: Term,
) {
    let sender = match &token.sender {
        Some(p) => Term::pid(p.clone()),
        None => atom("undefined"),
    };
    emit_seq_trace_event(
        table,
        SeqTraceType::Receive,
        token,
        sender,
        Term::pid(Pid::new(receiver.clone())),
        msg,
    );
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

    // -----------------------------------------------------------------------
    // seq_trace EVENT surface -- system tracer registry + event builder
    //
    // The system seq tracer lives on the process-wide fallback VmRegistries in
    // these unit tests (no Scheduler installs a slot-scoped Arc). That state is
    // shared across tests in the binary, so each event test serialises on
    // SEQ_EVENT_GUARD and clears the tracer in an RAII guard.
    // -----------------------------------------------------------------------

    use std::sync::Mutex;

    static SEQ_EVENT_GUARD: Mutex<()> = Mutex::new(());

    /// RAII: clears the system seq tracer on drop so a panicking test cannot
    /// leak the tracer pid into a sibling.
    struct ClearTracerOnDrop;
    impl Drop for ClearTracerOnDrop {
        fn drop(&mut self) {
            let _ = set_system_seq_tracer(None);
        }
    }

    /// Pull the head element of a tuple Term as an atom string.
    fn tuple_atom_at(t: &Term, i: usize) -> String {
        let ReprView::Tuple(elems) = t.view() else {
            panic!("expected tuple, got {t:?}");
        };
        match elems[i].view() {
            ReprView::Atom(a) => a.atom().as_str().to_string(),
            other => panic!("expected atom at {i}, got {other:?}"),
        }
    }

    #[test]
    fn system_tracer_set_get_roundtrip() {
        let _g = SEQ_EVENT_GUARD.lock().unwrap();
        let _clear = ClearTracerOnDrop;

        assert_eq!(get_system_seq_tracer(), None, "starts unset");
        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atom_table);
        let tracer = table.spawn(SpawnOpts::default());

        let prev = set_system_seq_tracer(Some(tracer.clone()));
        assert_eq!(prev, None, "prior tracer was None");
        assert_eq!(get_system_seq_tracer(), Some(tracer.clone()));

        let prev = set_system_seq_tracer(None);
        assert_eq!(prev, Some(tracer), "set returns the displaced tracer");
        assert_eq!(get_system_seq_tracer(), None, "cleared");
    }

    #[test]
    fn send_event_shape_matches_otp() {
        let _g = SEQ_EVENT_GUARD.lock().unwrap();
        let _clear = ClearTracerOnDrop;

        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());
        let tracer_pid = table.spawn(SpawnOpts::default());
        set_system_seq_tracer(Some(tracer_pid.clone()));

        let sender = Pid::new(sender_pid.clone());
        let to = Term::pid(dreamvm_term::Pid::new(recvr_pid.clone()));

        // label=42, send flag on, then send (deliver_send advances the serial).
        bif_seq_trace_2_inner(&sender, atom("label"), Term::int(42), &mut table).unwrap();
        bif_seq_trace_2_inner(&sender, atom("send"), atom("true"), &mut table).unwrap();
        table
            .deliver_send(&sender_pid, &to, Term::int(99), false)
            .unwrap();

        let token = table
            .get(&sender_pid)
            .and_then(|p| p.flags.seq_trace_token.clone())
            .unwrap();
        emit_seq_trace_send(&mut table, &token, &sender_pid, to, Term::int(99));

        // The tracer's mailbox must hold one event:
        //   {seq_trace, 42, {send, {0, 1}, SenderPid, RecvrPid, 99}}
        let events = table.get(&tracer_pid).unwrap().mailbox.peek_all();
        assert_eq!(events.len(), 1, "exactly one seq_trace event");
        let ev = &events[0];
        let ReprView::Tuple(top) = ev.view() else {
            panic!("event not a tuple");
        };
        assert_eq!(top.len(), 3, "no-timestamp form is a 3-tuple");
        assert_eq!(tuple_atom_at(ev, 0), "seq_trace");
        assert!(matches!(top[1].view(), ReprView::Int(42)), "label=42");

        let ReprView::Tuple(info) = top[2].view() else {
            panic!("info not a tuple");
        };
        assert_eq!(info.len(), 5, "info is the 5-tuple");
        assert_eq!(tuple_atom_at(&top[2], 0), "send");
        // {Lastcnt, Serial} = {0, 1} after the first send.
        let ReprView::Tuple(ser) = info[1].view() else {
            panic!("serial not a tuple");
        };
        assert!(matches!(ser[0].view(), ReprView::Int(0)), "lastcnt=0");
        assert!(matches!(ser[1].view(), ReprView::Int(1)), "serial=1");
        assert!(matches!(info[2].view(), ReprView::Pid(_)), "sender pid");
        assert!(matches!(info[3].view(), ReprView::Pid(_)), "receiver pid");
        assert!(matches!(info[4].view(), ReprView::Int(99)), "msg");
    }

    #[test]
    fn send_event_suppressed_when_flag_off() {
        let _g = SEQ_EVENT_GUARD.lock().unwrap();
        let _clear = ClearTracerOnDrop;

        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());
        let tracer_pid = table.spawn(SpawnOpts::default());
        set_system_seq_tracer(Some(tracer_pid.clone()));

        let sender = Pid::new(sender_pid.clone());
        let to = Term::pid(dreamvm_term::Pid::new(recvr_pid.clone()));
        // label set but `send` flag is OFF.
        bif_seq_trace_2_inner(&sender, atom("label"), Term::int(7), &mut table).unwrap();
        table
            .deliver_send(&sender_pid, &to, Term::int(1), false)
            .unwrap();
        let token = table
            .get(&sender_pid)
            .and_then(|p| p.flags.seq_trace_token.clone())
            .unwrap();
        emit_seq_trace_send(&mut table, &token, &sender_pid, to, Term::int(1));

        assert_eq!(
            table.get(&tracer_pid).unwrap().mailbox.peek_all().len(),
            0,
            "no event when the send flag is off"
        );
    }

    #[test]
    fn send_event_suppressed_when_no_system_tracer() {
        let _g = SEQ_EVENT_GUARD.lock().unwrap();
        let _clear = ClearTracerOnDrop;
        // No tracer set.
        assert_eq!(get_system_seq_tracer(), None);

        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());

        let sender = Pid::new(sender_pid.clone());
        let to = Term::pid(dreamvm_term::Pid::new(recvr_pid.clone()));
        bif_seq_trace_2_inner(&sender, atom("send"), atom("true"), &mut table).unwrap();
        bif_seq_trace_2_inner(&sender, atom("label"), Term::int(1), &mut table).unwrap();
        table
            .deliver_send(&sender_pid, &to, Term::int(1), false)
            .unwrap();
        let token = table
            .get(&sender_pid)
            .and_then(|p| p.flags.seq_trace_token.clone())
            .unwrap();
        // Should be a silent no-op (no tracer, nothing to deliver).
        emit_seq_trace_send(&mut table, &token, &sender_pid, to, Term::int(1));
        // recvr got the message but no tracer exists to receive an event.
        assert_eq!(table.get(&recvr_pid).unwrap().mailbox.len(), 1);
    }

    #[test]
    fn receive_event_shape_matches_otp() {
        let _g = SEQ_EVENT_GUARD.lock().unwrap();
        let _clear = ClearTracerOnDrop;

        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());
        let tracer_pid = table.spawn(SpawnOpts::default());
        set_system_seq_tracer(Some(tracer_pid.clone()));

        let sender = Pid::new(sender_pid.clone());
        let to = Term::pid(dreamvm_term::Pid::new(recvr_pid.clone()));
        // sender: label=5, send+receive flags on so the propagated token keeps them.
        bif_seq_trace_2_inner(&sender, atom("label"), Term::int(5), &mut table).unwrap();
        bif_seq_trace_2_inner(&sender, atom("receive"), atom("true"), &mut table).unwrap();
        table
            .deliver_send(&sender_pid, &to, Term::int(77), false)
            .unwrap();

        // Receiver consumes the message; the RECEIVE event reads the token AS
        // IT ARRIVED (captured before `apply_inbound_seq_trace_token` mutates
        // its lastcnt), mirroring `op_remove_message`.
        let recv_proc = table.get_mut(&recvr_pid).unwrap();
        recv_proc.mailbox.consume_current();
        let arrived = recv_proc.pop_mailbox_token().unwrap();
        recv_proc.apply_inbound_seq_trace_token(arrived.clone());
        emit_seq_trace_receive(&mut table, &arrived, &recvr_pid, Term::int(77));

        let events = table.get(&tracer_pid).unwrap().mailbox.peek_all();
        assert_eq!(events.len(), 1);
        let ev = &events[0];
        assert_eq!(tuple_atom_at(ev, 0), "seq_trace");
        let ReprView::Tuple(top) = ev.view() else {
            panic!()
        };
        assert!(matches!(top[1].view(), ReprView::Int(5)), "label=5");
        assert_eq!(tuple_atom_at(&top[2], 0), "receive");
        let ReprView::Tuple(info) = top[2].view() else {
            panic!()
        };
        // Sender slot is the originating pid (stamped into the token at send
        // time and carried through the propagated token).
        assert!(matches!(info[2].view(), ReprView::Pid(_)), "sender pid");
        assert!(matches!(info[3].view(), ReprView::Pid(_)), "receiver pid");
        assert!(matches!(info[4].view(), ReprView::Int(77)), "msg");
    }

    #[test]
    fn print_event_fires_and_advances_serial() {
        let _g = SEQ_EVENT_GUARD.lock().unwrap();
        let _clear = ClearTracerOnDrop;

        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atom_table);
        let caller_pid = table.spawn(SpawnOpts::default());
        let tracer_pid = table.spawn(SpawnOpts::default());
        set_system_seq_tracer(Some(tracer_pid.clone()));

        let caller = Pid::new(caller_pid.clone());
        bif_seq_trace_2_inner(&caller, atom("label"), Term::int(13), &mut table).unwrap();
        bif_seq_trace_2_inner(&caller, atom("print"), atom("true"), &mut table).unwrap();

        let fired = bif_seq_trace_print_1_inner(&caller, atom("hello"), &mut table).unwrap();
        assert!(matches!(fired.view(), ReprView::Atom(a) if a.atom().as_str() == "true"));

        let events = table.get(&tracer_pid).unwrap().mailbox.peek_all();
        assert_eq!(events.len(), 1, "print fired one event");
        let ev = &events[0];
        assert_eq!(tuple_atom_at(ev, 0), "seq_trace");
        let ReprView::Tuple(top) = ev.view() else {
            panic!()
        };
        assert_eq!(tuple_atom_at(&top[2], 0), "print");
        // PRINT event's receiver slot is [] (NIL) per OTP.
        let ReprView::Tuple(info) = top[2].view() else {
            panic!()
        };
        assert!(
            matches!(info[3].view(), ReprView::Nil),
            "print receiver is []"
        );
        // Serial advanced from 0 to 1: {Lastcnt, Serial} = {0, 1}.
        let ReprView::Tuple(ser) = info[1].view() else {
            panic!()
        };
        assert!(matches!(ser[0].view(), ReprView::Int(0)));
        assert!(matches!(ser[1].view(), ReprView::Int(1)));
    }

    #[test]
    fn print_without_token_or_tracer_returns_false() {
        let _g = SEQ_EVENT_GUARD.lock().unwrap();
        let _clear = ClearTracerOnDrop;

        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atom_table);
        let caller_pid = table.spawn(SpawnOpts::default());
        let caller = Pid::new(caller_pid.clone());
        // No token at all -> false (OTP have_no_seqtrace).
        let r = bif_seq_trace_print_1_inner(&caller, atom("x"), &mut table).unwrap();
        assert!(matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "false"));
    }

    #[test]
    fn timestamp_flag_appends_4th_element() {
        let _g = SEQ_EVENT_GUARD.lock().unwrap();
        let _clear = ClearTracerOnDrop;

        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());
        let tracer_pid = table.spawn(SpawnOpts::default());
        set_system_seq_tracer(Some(tracer_pid.clone()));

        let sender = Pid::new(sender_pid.clone());
        let to = Term::pid(dreamvm_term::Pid::new(recvr_pid.clone()));
        bif_seq_trace_2_inner(&sender, atom("send"), atom("true"), &mut table).unwrap();
        bif_seq_trace_2_inner(&sender, atom("timestamp"), atom("true"), &mut table).unwrap();
        table
            .deliver_send(&sender_pid, &to, Term::int(1), false)
            .unwrap();
        let token = table
            .get(&sender_pid)
            .and_then(|p| p.flags.seq_trace_token.clone())
            .unwrap();
        emit_seq_trace_send(&mut table, &token, &sender_pid, to, Term::int(1));

        let events = table.get(&tracer_pid).unwrap().mailbox.peek_all();
        let ReprView::Tuple(top) = events[0].view() else {
            panic!()
        };
        // {seq_trace, Label, Info, Timestamp} -- 4 elements under a TS flag.
        assert_eq!(top.len(), 4, "timestamp form is a 4-tuple");
        // OTP `timestamp` flag -> {MegaSecs, Secs, MicroSecs} 3-tuple.
        assert!(matches!(top[3].view(), ReprView::Tuple(ts) if ts.len() == 3));
    }
}
