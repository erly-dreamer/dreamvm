//! Inbound-distribution seq_trace token classification (#96a).
//!
//! # The residual this guards
//!
//! A message's seq_trace token is one of THREE OTP states (`ERL_MESSAGE_TOKEN`,
//! `erl_message.h`): `am_undefined` (PRESERVE the receiver's active token), `NIL`
//! (RESET it to `[]`), or a live 5-tuple (INSTALL it). For an INBOUND
//! distribution USER message OTP never uses the PRESERVE state: `dist.c` queues a
//! plain `DOP_SEND` / `DOP_REG_SEND` (no `_TT`) via `erts_queue_dist_message`
//! with a `NIL` token (`dist.c:2493`, `token = NIL`), so a token-holding receiver
//! RESETS to `[]` on receive; a `_TT` opcode carries the 5-tuple and INSTALLS.
//!
//! DREAM previously routed every tokenless inbound user send through the SYSTEM
//! door (`deliver_external`, `am_undefined` / PRESERVE), so a token-holding
//! receiver kept its stale token instead of resetting -- the inbound-dist half of
//! the send-reset residual (the local half, #90, already landed). This test drives
//! the real `apply_events_to_table` inbound-apply path against a real
//! `ProcessTable` and asserts the token ATTACHED to the delivered message
//! (`Nil` = RESET, `Token` = INSTALL, and PRESERVE for a genuine system delivery),
//! since the reset itself is applied by the interpreter when the receiver removes
//! the message. It is the ADR-0008-appropriate unit for the apply-path
//! classification (the wire decode is covered by the ETF round-trip tests; the
//! OTP-observable equivalence of the reset is covered by the `dreamvm escript`
//! `dream_seq_trace_send_reset_diff` differential and the 2-node
//! `dream_seq_trace_dist_send_reset_diff`).

#![cfg(not(feature = "term-heap-kernel-migration"))]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::apply_events_to_table;
use dreamvm_process::{MsgToken, ProcessTable, SeqTraceToken, SpawnOpts};
use dreamvm_resources::DistEvent;
use dreamvm_term::{OffHeapTerm, Pid as DreamPid, Term};

/// A fresh table with one parked receiver that holds an active seq_trace token
/// (label 55), so a PRESERVE-vs-RESET-vs-INSTALL delivery is distinguishable.
fn table_with_token_holder() -> (ProcessTable, Arc<AtomTable>, DreamPid) {
    let at = Arc::new(AtomTable::default());
    let mut table = ProcessTable::new(Arc::clone(&at));
    let pid = table.spawn(SpawnOpts::default());
    let tok = SeqTraceToken {
        label: Term::int(55),
        ..Default::default()
    };
    table
        .get_mut(&pid)
        .expect("receiver resident")
        .flags
        .seq_trace_token = Some(tok);
    (table, at, pid)
}

/// The seq_trace token attached to the receiver's head message, consumed.
fn delivered_token(table: &mut ProcessTable, pid: &DreamPid) -> Option<MsgToken> {
    table
        .get_mut(pid)
        .expect("receiver resident")
        .inbox
        .consume_current_message()
}

/// A well-formed 5-tuple wire token (`{Flags, Label, Serial, Sender, LastCnt}`)
/// carrying `label = 77`, the shape a `DOP_SEND_TT` control message embeds.
fn wire_token(sender: &DreamPid) -> Term {
    let tok = SeqTraceToken {
        label: Term::int(77),
        serial_curr: 3,
        ..Default::default()
    };
    tok.to_token_tuple(sender)
}

fn off(term: Term) -> OffHeapTerm {
    OffHeapTerm::detach(&term)
}

// ---------------------------------------------------------------------------
// DOP_SEND (op 2) -- tokenless inbound user send RESETS
// ---------------------------------------------------------------------------

#[test]
fn inbound_tokenless_send_resets_the_receiver_token() {
    let (mut table, at, pid) = table_with_token_holder();

    let events = vec![DistEvent::Send {
        to: pid.clone(),
        msg: off(Term::int(1)),
        trace_token: None, // non-`_TT` opcode -> OTP attaches NIL -> RESET
    }];
    let outcome = apply_events_to_table(events, &mut table, &at);
    assert_eq!(outcome.delivered, 1, "the send must deliver to a live pid");

    assert_eq!(
        delivered_token(&mut table, &pid),
        Some(MsgToken::Nil),
        "a tokenless inbound DOP_SEND must attach MsgToken::Nil (RESET), not \
         Undefined (PRESERVE) -- the #96a residual"
    );
}

// ---------------------------------------------------------------------------
// DOP_SEND_TT (op 12) -- inbound user send under a token INSTALLS it
// ---------------------------------------------------------------------------

#[test]
fn inbound_tokened_send_installs_the_wire_token() {
    let (mut table, at, pid) = table_with_token_holder();
    let token_term = wire_token(&pid);

    let events = vec![DistEvent::Send {
        to: pid.clone(),
        msg: off(Term::int(2)),
        trace_token: Some(off(token_term)),
    }];
    let outcome = apply_events_to_table(events, &mut table, &at);
    assert_eq!(outcome.delivered, 1);

    match delivered_token(&mut table, &pid) {
        Some(MsgToken::Token(t)) => assert_eq!(
            t.label,
            Term::int(77),
            "the installed token must be the decoded wire token (label 77)"
        ),
        other => panic!("a DOP_SEND_TT must INSTALL the carried token; got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// DOP_REG_SEND (op 6) -- tokenless registered-name send RESETS
// ---------------------------------------------------------------------------

#[test]
fn inbound_tokenless_reg_send_resets_the_receiver_token() {
    let (mut table, at, pid) = table_with_token_holder();
    let name = at.intern("a_registered_server").expect("intern name");
    table
        .register_name(name.clone(), pid.clone())
        .expect("register the receiver under a name");

    let events = vec![DistEvent::RegSend {
        to_name: "a_registered_server".to_string(),
        msg: off(Term::int(3)),
        trace_token: None,
    }];
    let outcome = apply_events_to_table(events, &mut table, &at);
    assert_eq!(outcome.delivered, 1);

    assert_eq!(
        delivered_token(&mut table, &pid),
        Some(MsgToken::Nil),
        "a tokenless inbound DOP_REG_SEND must RESET the receiver (Nil), not PRESERVE"
    );
}

// ---------------------------------------------------------------------------
// DOP_ALIAS_SEND / priority alias -- tokenless user alias send RESETS
// ---------------------------------------------------------------------------

#[test]
fn inbound_tokenless_alias_send_resets_the_receiver_token() {
    let (mut table, at, pid) = table_with_token_holder();
    // Mint a process alias owned by the receiver (the gen_server-reply / Task
    // ref shape); `deliver_external_user_prio` resolves it and RESETS on the
    // tokenless alias send.
    let alias = table
        .identity_domain()
        .mint_ref([9, 0, 0])
        .expect("valid local alias");
    table.insert_alias(alias.clone(), pid.clone());

    let events = vec![DistEvent::AliasSend {
        alias,
        msg: off(Term::int(4)),
        priority: false,
        trace_token: None,
    }];
    let outcome = apply_events_to_table(events, &mut table, &at);
    assert_eq!(outcome.delivered, 1);

    assert_eq!(
        delivered_token(&mut table, &pid),
        Some(MsgToken::Nil),
        "a tokenless inbound DOP_ALIAS_SEND must RESET the receiver (Nil), not PRESERVE"
    );
}

// ---------------------------------------------------------------------------
// DOP_ALIAS_SEND_TT (op 34) / op-37 TOKEN flag -- alias send INSTALLS
// ---------------------------------------------------------------------------

/// An alias send that carried a wire token INSTALLS it, exactly as
/// `DOP_SEND_TT` does for a pid target.
///
/// OTP reads `token = tuple[4]` in `case DOP_ALIAS_SEND_TT` (and `tuple[5]`
/// under `ERTS_DOP_ALTACT_SIG_FLG_TOKEN` on op 37) and hands it to
/// `erts_proc_sig_send_dist_altact_msg(from, to, edep, ede_hfrag, token, prio)`
/// -- the same `token` argument the pid-targeted arms pass. DREAM previously
/// hardcoded a reset here on the (false) premise that an inbound alias send
/// carries no wire token.
#[test]
fn inbound_tokened_alias_send_installs_the_wire_token() {
    let (mut table, at, pid) = table_with_token_holder();
    let alias = table
        .identity_domain()
        .mint_ref([10, 0, 0])
        .expect("valid local alias");
    table.insert_alias(alias.clone(), pid.clone());
    let token_term = wire_token(&pid);

    let events = vec![DistEvent::AliasSend {
        alias,
        msg: off(Term::int(5)),
        priority: false,
        trace_token: Some(off(token_term)),
    }];
    let outcome = apply_events_to_table(events, &mut table, &at);
    assert_eq!(outcome.delivered, 1);

    match delivered_token(&mut table, &pid) {
        Some(MsgToken::Token(t)) => assert_eq!(
            t.label,
            Term::int(77),
            "the installed token must be the decoded wire token (label 77)"
        ),
        other => panic!("a DOP_ALIAS_SEND_TT must INSTALL the carried token; got {other:?}"),
    }
}
