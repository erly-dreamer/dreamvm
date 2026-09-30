//! `erlang:seq_trace/2`, `seq_trace_print/{1,2}`, `seq_trace_info/1` BIFs.
//!
//! BEAM's sequential-trace (seq_trace) facility tags messages with a per-
//! process token; tagged messages cause trace events to fire on send,
//! receive, and print. Subsystems like `dbg` and OTP system-event capture
//! depend on the API surface being defined.
//!
//! DREAM stores the token on `ProcessFlags::seq_trace_token`. Local-node
//! propagation across send/receive is wired: when a process with an active
//! token sends a message, the token (with incremented serial) is embedded in
//! the message envelope; the receiver installs it on `remove_message`.
//! `seq_trace_info/1` reads back the stored values matching OTP's behaviour,
//! and `seq_trace_print/{1,2}` returns `false` when no token is set (matching
//! OTP's behaviour for an inactive print flag).
//!
//! The token's `label` is an arbitrary term (OTP 21+), not just an integer:
//! `erts_seq_trace` stores `arg2` verbatim and the label rides the events and
//! the dist wire as whatever the caller set. `seq_trace/2` materializes a
//! default token before reading the prior value, so it answers the default
//! (`0` / `false` / `{0,0}`), never `[]`, when no token existed.
//!
//! Cross-node propagation is wired: a remote send carries the token as the
//! trailing 5-tuple `{Flags, Label, Serial, Sender, LastCnt}` on the dist
//! `_TT` opcodes (`DOP_SEND_TT` / `DOP_REG_SEND_TT` / `DOP_SEND_SENDER_TT` /
//! `DOP_EXIT_TT`), encoded via `SeqTraceToken::to_token_tuple` and decoded
//! via `SeqTraceToken::try_from_dist_term` (see `dreamvm-distribution`). OTP's
//! standalone `DOP_SEQ_TRACE_TOKEN` op 6 is unused in the modern protocol; the
//! `_TT`-opcode carrier is the mechanism OTP uses. The `seq_trace` event
//! surface (`{seq_trace, Label, {send|receive|print, {Lastcnt, Serial}, Sender,
//! Receiver, Msg} [, Timestamp]}` messages to the node-global system seq tracer)
//! is wired below.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
use dreamvm_process::ProcessTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{MsgToken, SeqTraceToken};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::{
    OwnedSeqTraceToken, ResidentSeqTraceReceiveRecipe, ResidentSeqTraceSendRecipe,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
use dreamvm_term::Pid;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use erly_symbols::Atom;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_bif_macro::bif;

#[cfg(feature = "term-heap-kernel-migration")]
use crate::vm_registries::VmRegistries;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::vm_registries::current_or_fallback;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn nil() -> Term {
    Term::nil()
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bool_term(b: bool) -> Term {
    atom(if b { "true" } else { "false" })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn local_pid_key(pid: &Pid, table: &dreamvm_process::ResidentOps<'_>) -> Option<Pid> {
    pid.local_parts(table.identity_domain())?;
    Some(pid.clone())
}

/// Read `b` from a Term: accepts the atoms `true` / `false`. Returns None
/// on non-boolean input.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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

/// Encode a `serial` value as `{Prev, Curr}` tuple.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
///
/// OTP materializes a default token before reading the prior value, so a
/// previously-unset component returns the DEFAULT (label `0`, flags `false`,
/// serial `{0,0}`) -- `seq_trace/2` never returns `[]`. An invalid value
/// (non-bool flag, malformed `serial`, unknown component) is badarg and does
/// NOT leave a token behind.
///
/// OTP source: `erl_bif_trace.c::erts_seq_trace` / `new_seq_trace_token`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let comp_str = match component.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    // `sequential_trace_token` is the WHOLE-token component, not a field setter.
    // OTP `erts_seq_trace` (the `am_sequential_trace_token` arm) accepts ONLY
    // `[]` as the value: it clears the token (`SEQ_TRACE_TOKEN(p) = NIL`) and
    // returns the PRIOR whole token (the `{Flags, Label, Serial, From, LastCnt}`
    // 5-tuple, or `[]` when none) -- it does NOT materialize a default token. A
    // non-`[]` value is `THE_NON_VALUE` -> badarg. This is the clear leg of
    // `seq_trace:set_token/1` (the `set_token([])` save-and-restore idiom; the
    // tuple form decomposes into per-field `set_token2` calls in Erlang).
    //
    // OTP probe (29.0.5): `erlang:seq_trace(sequential_trace_token, 7)` ->
    // badarg; `set_token([])` after `set_token(label,17)`/`receive`/`print`
    // returns `{6,17,0,self(),0}` and leaves the token cleared.
    if comp_str == "sequential_trace_token" {
        if !matches!(value.view(), ReprView::Nil) {
            return Err(Exception::badarg_no_interner());
        }
        let Some(pid) = local_pid_key(caller, table) else {
            return Err(Exception::badarg_no_interner());
        };
        let prior = match table.take_seq_trace_token(&pid) {
            Some(token) => token.to_token_tuple(caller),
            None => nil(),
        };
        return Ok(prior);
    }

    // OTP `erts_seq_trace` validates the VALUE before materializing a token:
    // an invalid flag value or a malformed `serial` tuple returns BADARG
    // WITHOUT leaving a fresh token on the process (proved against OTP 29:
    // `seq_trace(serial, notuple)` -> badarg, then `seq_trace_info(serial)` is
    // still `[]`). So we decode + validate the component/value pair up front,
    // and only then create-or-fetch the token. The token defaults match
    // `new_seq_trace_token` (label `0`, serial `{0,0}`, flags `false`), so the
    // returned PRIOR value is that default when no token existed -- never `[]`.
    enum Set {
        Label(Term),
        Serial(i64, i64),
        Flag(SeqFlag, bool),
    }
    enum SeqFlag {
        Send,
        Recv,
        Print,
        Timestamp,
        Monotonic,
        StrictMonotonic,
    }

    let validated = match comp_str.as_str() {
        // The label is any term (OTP 21+): store it verbatim.
        "label" => Set::Label(value),
        "serial" => match value.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                match (elems[0].view(), elems[1].view()) {
                    (ReprView::Int(p), ReprView::Int(c)) => Set::Serial(p, c),
                    _ => return Err(Exception::badarg_no_interner()),
                }
            }
            _ => return Err(Exception::badarg_no_interner()),
        },
        "send"
        | "receive"
        | "print"
        | "timestamp"
        | "monotonic_timestamp"
        | "strict_monotonic_timestamp" => {
            let Some(v) = term_to_bool(&value) else {
                return Err(Exception::badarg_no_interner());
            };
            let flag = match comp_str.as_str() {
                "send" => SeqFlag::Send,
                "receive" => SeqFlag::Recv,
                "print" => SeqFlag::Print,
                "timestamp" => SeqFlag::Timestamp,
                "monotonic_timestamp" => SeqFlag::Monotonic,
                _ => SeqFlag::StrictMonotonic,
            };
            Set::Flag(flag, v)
        }
        _ => return Err(Exception::badarg_no_interner()),
    };

    let Some(pid) = local_pid_key(caller, table) else {
        return Err(Exception::badarg_no_interner());
    };
    // Read the PRIOR value (from the now-materialized token -- default when it
    // was just created) then apply the new value.
    let prior: Term = match validated {
        Set::Label(v) => table
            .set_seq_trace_label(&pid, v)
            .ok_or_else(Exception::badarg_no_interner)?,
        Set::Serial(p, c) => table
            .set_seq_trace_serial(&pid, p, c)
            .map(|(prev_lastcnt, prev_clock)| serial_tuple(prev_lastcnt, prev_clock))
            .ok_or_else(Exception::badarg_no_interner)?,
        Set::Flag(flag, v) => {
            let flag = match flag {
                SeqFlag::Send => dreamvm_process::SeqTraceFlag::Send,
                SeqFlag::Recv => dreamvm_process::SeqTraceFlag::Receive,
                SeqFlag::Print => dreamvm_process::SeqTraceFlag::Print,
                SeqFlag::Timestamp => dreamvm_process::SeqTraceFlag::Timestamp,
                SeqFlag::Monotonic => dreamvm_process::SeqTraceFlag::MonotonicTimestamp,
                SeqFlag::StrictMonotonic => dreamvm_process::SeqTraceFlag::StrictMonotonicTimestamp,
            };
            table
                .set_seq_trace_flag(&pid, flag, v)
                .map(bool_term)
                .ok_or_else(Exception::badarg_no_interner)?
        }
    };

    Ok(prior)
}

/// `erlang:seq_trace_info/1(What)` -- read a single seq_trace token
/// component for the calling process. Returns `{What, Value}` when a token
/// is set, or `[]` when none is set.
///
/// OTP source: `bif.c::seq_trace_info_1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let what_str = match what.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let Some(pid) = local_pid_key(caller, table) else {
        return Err(Exception::badarg_no_interner());
    };
    if table.resident_pid(&pid).is_none() {
        return Err(Exception::badarg_no_interner());
    }

    let Some(token) = table.seq_trace_token(&pid) else {
        // No token set. OTP's `erl_seq_trace_info` (the `have_no_seqtrace`
        // branch): the flag components -- including `spawn` -- answer
        // `{What, false}`; `label` and `serial` answer `[]`; anything else is
        // badarg. The `spawn` atom is ONLY accepted on this no-token path
        // (proved against OTP 29: `seq_trace_info(spawn)` with a token is
        // badarg).
        return match what_str.as_str() {
            "send"
            | "spawn"
            | "receive"
            | "print"
            | "timestamp"
            | "monotonic_timestamp"
            | "strict_monotonic_timestamp" => Ok(Term::tuple(vec![what, bool_term(false)])),
            "label" | "serial" => Ok(nil()),
            _ => Err(Exception::badarg_no_interner()),
        };
    };

    // Token present. `spawn` is NOT a stored flag, so it is badarg here even
    // though the no-token path answers `{spawn, false}` (OTP `erl_seq_trace_info`
    // lists `spawn` only in the `have_no_seqtrace` branch).
    let value: Term = match what_str.as_str() {
        "label" => token.label.clone(),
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    Ok(bool_term(do_seq_trace_print(table, caller, None, term)))
}

/// `erlang:seq_trace_print/2(Label, Term)` -- only emit if the calling
/// process's seq_trace label matches `Label`. Same fire-tracking semantics
/// as `/1`.
///
/// OTP source: `bif.c::seq_trace_print_2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // OTP `seq_trace_print_2` does NOT type-check the Label arg: it checks
    // `have_no_seqtrace` first (-> false), then `EQ(Label, token_label)`. Any
    // term is a valid Label and a mismatch is `false`, never badarg. The label
    // is compared with `=:=`, which is exactly DREAM's `Term: Eq`.
    Ok(bool_term(do_seq_trace_print(
        table,
        caller,
        Some(label),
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn do_seq_trace_print(
    table: &mut dreamvm_process::ResidentOps<'_>,
    pid: &Pid,
    match_label: Option<Term>,
    msg: Term,
) -> bool {
    let Some(pid_key) = local_pid_key(pid, table) else {
        return false;
    };
    // Snapshot whether the print would fire and advance the serial in one
    // borrow, then emit with the (cloned) updated token.
    let token = {
        let Some(token) = table.seq_trace_token(&pid_key) else {
            return false;
        };
        if !token.print {
            return false;
        }
        // `/2`: fire only when the token's label is `=:=` the requested label
        // (OTP's `EQ`); `Term: Eq` is `=:=`.
        if let Some(want) = &match_label
            && token.label != *want
        {
            return false;
        }
        // OTP: `seq_trace_update_serial(p)` runs before `seq_trace_output`.
        // It also stamps the caller as the token's sender.
        table
            .advance_seq_trace_for_send(&pid_key)
            .expect("the checked seq-trace token remains installed")
    };
    // OTP passes NIL as the receiver for a PRINT event.
    emit_seq_trace_event(
        table,
        SeqTraceType::Print,
        &token,
        Term::pid(pid.clone()),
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqTraceType {
    /// A token-carrying message was sent (gated on the token's `send` flag).
    Send,
    /// A token-carrying message was received (gated on the token's `recv` flag).
    Receive,
    /// `seq_trace:print/{1,2}` fired (gated on the token's `print` flag).
    Print,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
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
///
/// # Panics
///
/// Panics if `vm.system_seq_tracer`'s `RwLock` is poisoned, i.e. a prior
/// holder of the lock panicked while holding it.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn set_system_seq_tracer(tracer: Option<Pid>) -> Option<Pid> {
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
///
/// # Panics
///
/// Panics if `vm.system_seq_tracer`'s `RwLock` is poisoned, i.e. a prior
/// holder of the lock panicked while holding it.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn get_system_seq_tracer() -> Option<Pid> {
    let vm = current_or_fallback();
    vm.system_seq_tracer.read().unwrap().clone()
}

#[cfg(feature = "term-heap-kernel-migration")]
const SELECTED_SEQ_TRACE_SEND: i64 = 0x01;
#[cfg(feature = "term-heap-kernel-migration")]
const SELECTED_SEQ_TRACE_RECEIVE: i64 = 0x02;
#[cfg(feature = "term-heap-kernel-migration")]
const SELECTED_SEQ_TRACE_TIMESTAMP: i64 = 0x08;
#[cfg(feature = "term-heap-kernel-migration")]
const SELECTED_SEQ_TRACE_STRICT_MONOTONIC_TIMESTAMP: i64 = 0x10;
#[cfg(feature = "term-heap-kernel-migration")]
const SELECTED_SEQ_TRACE_MONOTONIC_TIMESTAMP: i64 = 0x20;

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_timestamp_type(flags: i64) -> u32 {
    use dreamvm_trace::flags::{TRACE_TS_MONOTONIC, TRACE_TS_NOW, TRACE_TS_STRICT_MONOTONIC};

    if flags & SELECTED_SEQ_TRACE_TIMESTAMP != 0 {
        TRACE_TS_NOW
    } else if flags & SELECTED_SEQ_TRACE_STRICT_MONOTONIC_TIMESTAMP != 0 {
        TRACE_TS_STRICT_MONOTONIC
    } else if flags & SELECTED_SEQ_TRACE_MONOTONIC_TIMESTAMP != 0 {
        TRACE_TS_MONOTONIC
    } else {
        0
    }
}

/// Select one native receive event against an explicit VM and retain its two
/// immutable term roles for destination-owned publication.
///
/// The native host has already installed the arriving token and detached the
/// message and arbitrary label from the receiver. This function consumes those
/// roles, applies the token's receive gate, snapshots the exact VM's system
/// sequential tracer and timestamp, and returns a process-owned recipe. The
/// scheduler must route that recipe to `tracer`, install both roles under the
/// tracer's complete root inventory, and publish it before running another host
/// callback or completing a fatal host exit.
///
/// An external terminal selected at this artificial retry boundary keeps its
/// reason in the receiver's root inventory until publication succeeds. The
/// selected terminal then takes precedence over the retained callback message,
/// which host teardown retires under containment.
///
/// No ambient VM lookup or resident term view is permitted on this path.
///
/// OTP emits the receive event before unlinking the mailbox entry and resuming
/// process execution. See `erts/emulator/beam/emu/msg_instrs.tab:144-225` and
/// the JIT mirror in `beam_jit_common.cpp:1078-1167`.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn prepare_selected_receive_event(
    vm: &VmRegistries,
    receiver: &Pid,
    message: OwnedTerm,
    token: OwnedSeqTraceToken,
) -> Option<(Pid, ResidentSeqTraceReceiveRecipe)> {
    if !token.is_current() { return None; }
    let generation = token.event_generation();
    let (label, flags, serial, sender, last_count) = token.into_receive_event_parts();
    if flags & SELECTED_SEQ_TRACE_RECEIVE == 0 {
        return None;
    }
    let tracer = vm
        .system_seq_tracer
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()?;
    let timestamp = dreamvm_trace::message::snapshot_timestamp(selected_timestamp_type(flags));
    Some((
        tracer,
        ResidentSeqTraceReceiveRecipe::new(
            message,
            label,
            last_count,
            serial,
            sender,
            receiver.clone(),
            timestamp,
        ).with_generation(generation),
    ))
}

/// Select one SEND event against an explicit VM and retain its two immutable
/// term roles for destination-owned publication.
///
/// The caller has already prepared the sender token and detached the message
/// and label as one source-conserving cohort. This gate consumes those roles,
/// freezes the exact system tracer and timestamp, and fails closed if the
/// prepared token lacks its exact sender identity.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub fn prepare_selected_send_event(
    vm: &VmRegistries,
    receiver: dreamvm_process::ResidentSeqTraceSendReceiver,
    message: OwnedTerm,
    token: OwnedSeqTraceToken,
) -> Result<Option<(Pid, ResidentSeqTraceSendRecipe)>, (OwnedTerm, OwnedSeqTraceToken)> {
    if !token.is_current() { return Ok(None); }
    let generation = token.event_generation();
    let (label, flags, serial, sender, last_count) = match token.try_into_send_event_parts() {
        Ok(parts) => parts,
        Err(token) => return Err((message, token)),
    };
    if flags & SELECTED_SEQ_TRACE_SEND == 0 {
        drop(label);
        return Ok(None);
    }
    let tracer = vm
        .system_seq_tracer
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let Some(tracer) = tracer else {
        drop(label);
        return Ok(None);
    };
    let timestamp = dreamvm_trace::message::snapshot_timestamp(selected_timestamp_type(flags));
    Ok(Some((
        tracer,
        ResidentSeqTraceSendRecipe::new(
            message, label, last_count, serial, sender, receiver, timestamp,
        ).with_generation(generation),
    )))
}

/// Map the token's timestamp flags to the trace-flags TS-type the shared
/// `timestamp_term` builder understands.
///
/// The three forms are mutually exclusive; `now` (`timestamp`) wins, then
/// strict-monotonic, then monotonic. This is the same precedence
/// `SeqTraceToken::to_token_tuple` encodes. Returns `0` when no TS flag is set
/// (the event stays the 3-element `{seq_trace, Label, Info}` shape).
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    let mut elems = vec![atom("seq_trace"), token.label.clone(), info];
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn emit_seq_trace_event(
    table: &mut dreamvm_process::ResidentOps<'_>,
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_seq_trace_send(
    table: &mut dreamvm_process::ResidentOps<'_>,
    token: &SeqTraceToken,
    sender: &dreamvm_term::Pid,
    receiver: Term,
    msg: Term,
) {
    let Some(sender) = table.resident_pid(sender) else {
        return;
    };
    emit_seq_trace_event(
        table,
        SeqTraceType::Send,
        token,
        Term::pid(sender),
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn emit_seq_trace_receive(
    table: &mut dreamvm_process::ResidentOps<'_>,
    token: &SeqTraceToken,
    receiver: &dreamvm_term::Pid,
    msg: Term,
) {
    let Some(receiver) = table.resident_pid(receiver) else {
        return;
    };
    let sender = match &token.sender {
        Some(p) => Term::pid(p.clone()),
        None => atom("undefined"),
    };
    emit_seq_trace_event(
        table,
        SeqTraceType::Receive,
        token,
        sender,
        Term::pid(receiver),
        msg,
    );
}

/// Apply sequential-trace token semantics after a native process removes one
/// mailbox message.
///
/// Bytecode receive performs this work in `remove_message`. Native Rust hosts,
/// fibers, and mailbox-await consumers remove messages outside the interpreter,
/// so they call this helper after removing the term and its inline [`MsgToken`]
/// together. Ordinary process `receive` tracing already fired when the message
/// became visible in the mailbox. Removal preserves, resets, or installs the
/// receiver's sequential-trace token and, for an installed token, emits the
/// sequential `receive` event using the fields as they arrived.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn apply_native_receive_semantics(
    table: &mut dreamvm_process::ResidentOps<'_>,
    receiver: &dreamvm_term::Pid,
    msg: &Term,
    token: MsgToken,
) {
    let arrived = match token {
        MsgToken::Undefined => None,
        MsgToken::Nil => {
            table.reset_seq_trace_token(receiver);
            None
        }
        MsgToken::Token(token) => {
            let arrived = (*token).clone();
            table.apply_inbound_seq_trace_token(receiver, *token);
            Some(arrived)
        }
    };

    if let Some(token) = arrived {
        emit_seq_trace_receive(table, &token, receiver, msg.clone());
    }
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_process::SpawnOpts;
    use std::sync::Arc;

    fn table_in_fresh_domain(atom_table: Arc<AtomTable>) -> ProcessTable {
        let domain = dreamvm_term::VmIdentityDomain::new();
        ProcessTable::new_in_domain(atom_table, domain)
    }

    fn setup() -> (ProcessTable, Pid) {
        let atom_table = Arc::new(AtomTable::default());
        let mut table = table_in_fresh_domain(atom_table);
        let pid = table.spawn(SpawnOpts::default());
        (table, pid)
    }

    fn local_pid(table: &dreamvm_process::ResidentOps<'_>, pid: Pid) -> Pid {
        table
            .resident_pid(&pid)
            .expect("spawned test pid remains resident in its exact VM domain")
    }

    /// `seq_trace_info/1` with NO token: OTP's `have_no_seqtrace` branch
    /// answers `{What, false}` for the flag components (including `spawn`, which
    /// is ONLY valid on this path), `[]` for `label` / `serial`, and badarg for
    /// anything else. Proved against OTP 29.0.5.
    #[test]
    fn seq_trace_info_no_token_matches_otp() {
        let (mut table, pid) = setup();
        let caller = local_pid(&dreamvm_process::ResidentOps::bind(&mut table, None), pid);

        // Flags -> {What, false}, even with no token.
        for flag in [
            "send",
            "spawn",
            "receive",
            "print",
            "timestamp",
            "monotonic_timestamp",
            "strict_monotonic_timestamp",
        ] {
            let res = bif_seq_trace_info_1_inner(
                &caller,
                atom(flag),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .unwrap();
            match res.view() {
                ReprView::Tuple(e) => {
                    assert_eq!(e.len(), 2);
                    assert!(
                        matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == flag),
                        "tag is {flag}"
                    );
                    assert!(
                        matches!(e[1].view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
                        "{flag} is false with no token"
                    );
                }
                other => panic!("{flag}: expected {{{flag}, false}}, got {other:?}"),
            }
        }

        // label / serial -> [].
        for comp in ["label", "serial"] {
            let res = bif_seq_trace_info_1_inner(
                &caller,
                atom(comp),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .unwrap();
            assert!(
                matches!(res.view(), ReprView::Nil),
                "{comp} is [] with no token"
            );
        }

        // Unknown component -> badarg.
        assert!(
            bif_seq_trace_info_1_inner(
                &caller,
                atom("bogus"),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None)
            )
            .is_err()
        );

        // `spawn` WITH a token -> badarg (only valid on the no-token path).
        bif_seq_trace_2_inner(
            &caller,
            atom("label"),
            Term::int(1),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(
            bif_seq_trace_info_1_inner(
                &caller,
                atom("spawn"),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None)
            )
            .is_err(),
            "spawn is badarg once a token exists"
        );
    }

    #[test]
    fn seq_trace_set_label_then_read_back() {
        let (mut table, pid) = setup();
        let caller = local_pid(&dreamvm_process::ResidentOps::bind(&mut table, None), pid);
        let prev = bif_seq_trace_2_inner(
            &caller,
            atom("label"),
            Term::int(42),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        // OTP materializes a default token first, so the prior label is the
        // default `0` -- NOT `[]`. (`seq_trace/2` never returns `[]`.)
        assert!(matches!(prev.view(), ReprView::Int(0)), "prior label is 0");
        let info = bif_seq_trace_info_1_inner(
            &caller,
            atom("label"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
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
        let caller = local_pid(&dreamvm_process::ResidentOps::bind(&mut table, None), pid);
        // No print flag set yet -- seq_trace_print/1 must return false.
        let fires = bif_seq_trace_print_1_inner(
            &caller,
            atom("anything"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(matches!(fires.view(), ReprView::Atom(a) if a.atom().as_str() == "false"));
        bif_seq_trace_2_inner(
            &caller,
            atom("print"),
            atom("true"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        let fires = bif_seq_trace_print_1_inner(
            &caller,
            atom("anything"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(matches!(fires.view(), ReprView::Atom(a) if a.atom().as_str() == "true"));
    }

    #[test]
    fn seq_trace_serial_round_trip() {
        let (mut table, pid) = setup();
        let caller = local_pid(&dreamvm_process::ResidentOps::bind(&mut table, None), pid);
        let serial = serial_tuple(0, 7);
        bif_seq_trace_2_inner(
            &caller,
            atom("serial"),
            serial,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        let info = bif_seq_trace_info_1_inner(
            &caller,
            atom("serial"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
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
        let caller = local_pid(&dreamvm_process::ResidentOps::bind(&mut table, None), pid);
        let res = bif_seq_trace_2_inner(
            &caller,
            atom("nope"),
            atom("true"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        );
        assert!(res.is_err());
    }

    /// `seq_trace/2` materializes a default token before reading the prior
    /// value, so a SET on a process with no token returns the DEFAULT prior --
    /// label `0`, flags `false`, serial `{0,0}` -- never `[]`. Proved against
    /// OTP 29.0.5 (`set_token(label, 99)` -> `0`, `set_token(send, true)` ->
    /// `false`, `set_token(serial, {3,9})` -> `{0,0}`).
    #[test]
    fn seq_trace_set_no_token_returns_default_prior_not_nil() {
        let (mut table, pid) = setup();
        let caller = local_pid(&dreamvm_process::ResidentOps::bind(&mut table, None), pid);

        // label on a fresh process -> prior is 0, NOT [].
        let prev = bif_seq_trace_2_inner(
            &caller,
            atom("label"),
            Term::int(99),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(
            matches!(prev.view(), ReprView::Int(0)),
            "fresh label prior is 0"
        );

        // Each flag on a fresh process -> prior is false, NOT [].
        for flag in [
            "send",
            "receive",
            "print",
            "timestamp",
            "monotonic_timestamp",
            "strict_monotonic_timestamp",
        ] {
            let (mut t, p) = setup();
            let c = local_pid(&dreamvm_process::ResidentOps::bind(&mut t, None), p);
            let prev = bif_seq_trace_2_inner(
                &c,
                atom(flag),
                atom("true"),
                &mut dreamvm_process::ResidentOps::bind(&mut t, None),
            )
            .unwrap();
            assert!(
                matches!(prev.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
                "{flag} fresh prior is false, not []"
            );
        }

        // serial on a fresh process -> prior is {0,0}, NOT [].
        let (mut t, p) = setup();
        let c = local_pid(&dreamvm_process::ResidentOps::bind(&mut t, None), p);
        let prev = bif_seq_trace_2_inner(
            &c,
            atom("serial"),
            serial_tuple(3, 9),
            &mut dreamvm_process::ResidentOps::bind(&mut t, None),
        )
        .unwrap();
        match prev.view() {
            ReprView::Tuple(e) => {
                assert_eq!(e.len(), 2);
                assert!(matches!(e[0].view(), ReprView::Int(0)));
                assert!(matches!(e[1].view(), ReprView::Int(0)));
            }
            other => panic!("fresh serial prior is {{0,0}}, got {other:?}"),
        }
    }

    /// A badarg `seq_trace/2` (malformed `serial`, non-bool flag, unknown
    /// component) must NOT leave a fresh token on the process -- OTP validates
    /// the value before `new_seq_trace_token`. Proved against OTP 29.0.5:
    /// `set_token(serial, notuple)` -> badarg, then `seq_trace_info(serial)` is
    /// still `[]`.
    #[test]
    fn seq_trace_badarg_set_leaves_no_token() {
        // Malformed serial.
        let (mut table, pid) = setup();
        let caller = local_pid(&dreamvm_process::ResidentOps::bind(&mut table, None), pid);
        assert!(
            bif_seq_trace_2_inner(
                &caller,
                atom("serial"),
                atom("notuple"),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None)
            )
            .is_err()
        );
        let info = bif_seq_trace_info_1_inner(
            &caller,
            atom("serial"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(
            matches!(info.view(), ReprView::Nil),
            "no token after bad serial set"
        );

        // Non-bool flag value.
        let (mut t, p) = setup();
        let c = local_pid(&dreamvm_process::ResidentOps::bind(&mut t, None), p);
        assert!(
            bif_seq_trace_2_inner(
                &c,
                atom("send"),
                atom("notabool"),
                &mut dreamvm_process::ResidentOps::bind(&mut t, None)
            )
            .is_err()
        );
        let info = bif_seq_trace_info_1_inner(
            &c,
            atom("label"),
            &mut dreamvm_process::ResidentOps::bind(&mut t, None),
        )
        .unwrap();
        assert!(
            matches!(info.view(), ReprView::Nil),
            "no token after bad flag set"
        );
    }

    /// The label is an arbitrary term (OTP 21+), not just an integer. A tuple /
    /// atom label round-trips through `seq_trace/2` + `seq_trace_info/1` intact,
    /// and rides the emitted event as the `Label` slot. Proved against OTP
    /// 29.0.5 (`set_token(label, {complex,...})` -> `get_token(label)` returns
    /// it verbatim; events carry `{seq_trace, {my,label}, ...}`).
    #[test]
    fn seq_trace_label_is_any_term() {
        let _g = SEQ_EVENT_GUARD.lock().unwrap();
        let _clear = ClearTracerOnDrop;

        let (mut table, pid) = setup();
        let caller = local_pid(&dreamvm_process::ResidentOps::bind(&mut table, None), pid);
        let label = Term::tuple(vec![atom("my"), Term::int(7)]);

        bif_seq_trace_2_inner(
            &caller,
            atom("label"),
            label.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        let info = bif_seq_trace_info_1_inner(
            &caller,
            atom("label"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        match info.view() {
            ReprView::Tuple(e) => {
                assert_eq!(e.len(), 2);
                assert_eq!(e[1], label, "tuple label round-trips verbatim");
            }
            other => panic!("expected {{label, {{my,7}}}}, got {other:?}"),
        }

        // The event carries the tuple label in the `Label` slot.
        let tracer_pid = table.spawn(SpawnOpts::default());
        let tracer = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            tracer_pid.clone(),
        );
        set_system_seq_tracer(Some(tracer));
        bif_seq_trace_2_inner(
            &caller,
            atom("print"),
            atom("true"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        let fired = bif_seq_trace_print_1_inner(
            &caller,
            atom("hi"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(matches!(fired.view(), ReprView::Atom(a) if a.atom().as_str() == "true"));

        let events = table.get(&tracer_pid).unwrap().inbox.peek_all();
        assert_eq!(events.len(), 1);
        let ReprView::Tuple(top) = events[0].view() else {
            panic!("event not a tuple");
        };
        assert_eq!(top[1], label, "event Label slot carries the tuple label");
    }

    #[test]
    fn seq_trace_print_2_requires_matching_label() {
        let (mut table, pid) = setup();
        let caller = local_pid(&dreamvm_process::ResidentOps::bind(&mut table, None), pid);
        bif_seq_trace_2_inner(
            &caller,
            atom("label"),
            Term::int(7),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        bif_seq_trace_2_inner(
            &caller,
            atom("print"),
            atom("true"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        // Mismatched label -> false.
        let res = bif_seq_trace_print_2_inner(
            &caller,
            Term::int(99),
            nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "false"));
        // Matching label -> true.
        let res = bif_seq_trace_print_2_inner(
            &caller,
            Term::int(7),
            nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "true"));
    }

    /// `seq_trace_print/2`'s Label arg is any term, compared with `=:=`, and is
    /// NOT type-checked: `have_no_seqtrace` is the first gate so a non-integer
    /// label never badargs (OTP `seq_trace_print_2`). Proved against OTP 29.0.5
    /// (`print({a,b}, msg)` with label `{a,b}` -> fires; `print(99, ...)` with
    /// label `{a,b}` -> false, not badarg).
    #[test]
    fn seq_trace_print_2_term_label() {
        let (mut table, pid) = setup();
        let caller = local_pid(&dreamvm_process::ResidentOps::bind(&mut table, None), pid);
        let label = Term::tuple(vec![atom("a"), atom("b")]);
        bif_seq_trace_2_inner(
            &caller,
            atom("label"),
            label.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        bif_seq_trace_2_inner(
            &caller,
            atom("print"),
            atom("true"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();

        // A non-matching term label -> false (no badarg).
        let mismatch = Term::tuple(vec![atom("x"), atom("y")]);
        let res = bif_seq_trace_print_2_inner(
            &caller,
            mismatch,
            nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "false"));

        // A non-matching INTEGER label against a tuple token label -> false,
        // not badarg (the divergence: DREAM used to require an integer arg).
        let res = bif_seq_trace_print_2_inner(
            &caller,
            Term::int(99),
            nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "false"));

        // The matching tuple label fires.
        let res = bif_seq_trace_print_2_inner(
            &caller,
            label,
            nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "true"));
    }

    // -----------------------------------------------------------------------
    // Token propagation -- send path
    //
    // These tests exercise the table-level token embedding in
    // `ProcessTable::deliver_send`. The receive-side installation
    // (`op_remove_message` calling `consume_current_message_token` +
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
        let mut table = table_in_fresh_domain(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());

        let sender = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            sender_pid.clone(),
        );

        // Set label=42 on sender.
        bif_seq_trace_2_inner(
            &sender,
            atom("label"),
            Term::int(42),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();

        // Send a message from sender to receiver.
        let msg = Term::int(99);
        let to = Term::pid(local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            recvr_pid.clone(),
        ));
        table
            .deliver_send(&sender_pid, &to, &msg, false)
            .expect("deliver_send");

        // Inspect the receiver's first message token.
        let recv_proc = table.get_mut(&recvr_pid).expect("recv exists");
        assert_eq!(
            recv_proc.inbox.message_len(),
            1,
            "receiver must have one message"
        );
        let token = recv_proc
            .inbox
            .message_token(0)
            .flatten()
            .cloned()
            .expect("token must be Some");
        assert_eq!(
            token.label,
            Term::int(42),
            "embedded token must carry sender's label"
        );
        // OTP: LastCnt remains the process's initial 0; Serial increments to 1.
        assert_eq!(
            token.serial_prev, 0,
            "serial_prev must carry process LastCnt=0"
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
        let mut table = table_in_fresh_domain(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());

        let sender = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            sender_pid.clone(),
        );
        let to = Term::pid(local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            recvr_pid.clone(),
        ));

        bif_seq_trace_2_inner(
            &sender,
            atom("label"),
            Term::int(7),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();

        // First send.
        table
            .deliver_send(&sender_pid, &to, &Term::int(1), false)
            .unwrap();
        // Second send.
        table
            .deliver_send(&sender_pid, &to, &Term::int(2), false)
            .unwrap();

        let recv_proc = table.get_mut(&recvr_pid).expect("recv exists");
        assert_eq!(recv_proc.inbox.message_len(), 2);

        let tok1 = recv_proc
            .inbox
            .message_token(0)
            .expect("msg1 exists")
            .expect("msg1 token");
        let tok2 = recv_proc
            .inbox
            .message_token(1)
            .expect("msg2 exists")
            .expect("msg2 token");

        assert_eq!(tok1.serial_curr, 1, "first msg serial_curr=1");
        assert_eq!(tok1.serial_prev, 0, "first msg serial_prev=0");
        assert_eq!(tok2.serial_curr, 2, "second msg serial_curr=2");
        assert_eq!(tok2.serial_prev, 0, "second send preserves LastCnt=0");
    }

    #[test]
    fn receive_side_installs_token_on_process() {
        // Simulate the receive path by manually calling the two methods that
        // `op_remove_message` calls: `consume_current_message_token()` +
        // `apply_inbound_seq_trace_token()`.
        //
        // Verifies that after consuming the message the receiver has a token
        // with the sender's label and that its serial counters are updated per
        // OTP `msg_instrs.tab:195-199`.
        //
        // OTP source: `emu/msg_instrs.tab:179-199`.
        let atom_table = Arc::new(AtomTable::default());
        let mut table = table_in_fresh_domain(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());

        let sender = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            sender_pid.clone(),
        );
        let to = Term::pid(local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            recvr_pid.clone(),
        ));

        bif_seq_trace_2_inner(
            &sender,
            atom("label"),
            Term::int(55),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        table
            .deliver_send(&sender_pid, &to, &Term::int(0), false)
            .unwrap();

        // Simulate op_remove_message on the receiver.
        let recv_proc = table.get_mut(&recvr_pid).expect("recv exists");
        let inbound = recv_proc.consume_current_message_token();
        assert!(inbound.is_some(), "inbound token must be Some");
        recv_proc.apply_inbound_seq_trace_token(inbound.unwrap());

        // Verify receiver's seq_trace_token was installed.
        let tok = recv_proc
            .flags
            .seq_trace_token
            .as_ref()
            .expect("receiver must have a token after receive");

        assert_eq!(
            tok.label,
            Term::int(55),
            "receiver token carries sender label"
        );
        // The installed token remains the exact arrived event snapshot. OTP
        // moves the receiver's process-local LastCnt/clock beneath it.
        assert_eq!(tok.serial_prev, 0, "arrived LastCnt snapshot is retained");
        assert_eq!(tok.serial_curr, 1, "arrived Serial snapshot is retained");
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
        let mut table = table_in_fresh_domain(atom_table);
        let a_pid = table.spawn(SpawnOpts::default());
        let b_pid = table.spawn(SpawnOpts::default());
        let c_pid = table.spawn(SpawnOpts::default());

        let a = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            a_pid.clone(),
        );
        let to_b = Term::pid(local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            b_pid.clone(),
        ));
        let to_c = Term::pid(local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            c_pid.clone(),
        ));

        // A sets label=99 and sends to B (A's send: serial 0->1).
        bif_seq_trace_2_inner(
            &a,
            atom("label"),
            Term::int(99),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        table
            .deliver_send(&a_pid, &to_b, &Term::int(1), false)
            .unwrap();

        // B receives the message: install A's token (serial_curr=1).
        {
            let b_proc = table.get_mut(&b_pid).expect("B exists");
            let tok = b_proc.consume_current_message_token().expect("B has token");
            b_proc.apply_inbound_seq_trace_token(tok);
            // B keeps the arrived `{LastCnt, Serial}` snapshot `{0, 1}` while
            // its process-local LastCnt and clock both become 1.
            let b_tok = b_proc.flags.seq_trace_token.as_ref().unwrap();
            assert_eq!(b_tok.serial_curr, 1, "B's serial_curr after receive");
            assert_eq!(b_tok.serial_prev, 0, "B retains the arrived LastCnt");
        }

        // B sends to C (B's send: serial 1->2).
        table
            .deliver_send(&b_pid, &to_c, &Term::int(2), false)
            .unwrap();

        // C's mailbox_tokens must have serial_curr=2.
        let c_proc = table.get_mut(&c_pid).expect("C exists");
        let c_tok = c_proc
            .inbox
            .message_token(0)
            .flatten()
            .cloned()
            .expect("C has token");
        assert_eq!(
            c_tok.label,
            Term::int(99),
            "token label propagates through the chain"
        );
        assert_eq!(c_tok.serial_curr, 2, "C's message has serial=2");
        assert_eq!(
            c_tok.serial_prev, 1,
            "C's message LastCnt=1 (B's most recent receive)"
        );
    }

    #[test]
    fn send_without_token_leaves_none_in_slot() {
        // A process with no seq_trace token sends a message. The receiver's
        // mailbox_tokens slot must be None (no token attached).
        let atom_table = Arc::new(AtomTable::default());
        let mut table = table_in_fresh_domain(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());

        let to = Term::pid(local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            recvr_pid.clone(),
        ));
        table
            .deliver_send(&sender_pid, &to, &Term::int(42), false)
            .unwrap();

        let recv_proc = table.get_mut(&recvr_pid).expect("recv exists");
        // Message exists but carries no token.
        assert!(
            matches!(recv_proc.inbox.message_token(0), Some(None)),
            "untokenised send must produce a None token slot"
        );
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
        let mut table = table_in_fresh_domain(atom_table);
        let tracer_key = table.spawn(SpawnOpts::default());
        let tracer = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            tracer_key,
        );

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
        let mut table = table_in_fresh_domain(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());
        let tracer_pid = table.spawn(SpawnOpts::default());
        let tracer = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            tracer_pid.clone(),
        );
        set_system_seq_tracer(Some(tracer));

        let sender = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            sender_pid.clone(),
        );
        let to = Term::pid(local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            recvr_pid.clone(),
        ));

        // label=42, send flag on, then send (deliver_send advances the serial).
        bif_seq_trace_2_inner(
            &sender,
            atom("label"),
            Term::int(42),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        bif_seq_trace_2_inner(
            &sender,
            atom("send"),
            atom("true"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        table
            .deliver_send(&sender_pid, &to, &Term::int(99), false)
            .unwrap();

        let token = table
            .get(&sender_pid)
            .and_then(|p| p.flags.seq_trace_token.clone())
            .unwrap();
        emit_seq_trace_send(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &token,
            &sender_pid,
            to,
            Term::int(99),
        );

        // The tracer's mailbox must hold one event:
        //   {seq_trace, 42, {send, {0, 1}, SenderPid, RecvrPid, 99}}
        let events = table.get(&tracer_pid).unwrap().inbox.peek_all();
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
        let mut table = table_in_fresh_domain(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());
        let tracer_pid = table.spawn(SpawnOpts::default());
        let tracer = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            tracer_pid.clone(),
        );
        set_system_seq_tracer(Some(tracer));

        let sender = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            sender_pid.clone(),
        );
        let to = Term::pid(local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            recvr_pid.clone(),
        ));
        // label set but `send` flag is OFF.
        bif_seq_trace_2_inner(
            &sender,
            atom("label"),
            Term::int(7),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        table
            .deliver_send(&sender_pid, &to, &Term::int(1), false)
            .unwrap();
        let token = table
            .get(&sender_pid)
            .and_then(|p| p.flags.seq_trace_token.clone())
            .unwrap();
        emit_seq_trace_send(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &token,
            &sender_pid,
            to,
            Term::int(1),
        );

        assert_eq!(
            table.get(&tracer_pid).unwrap().inbox.peek_all().len(),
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
        let mut table = table_in_fresh_domain(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());

        let sender = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            sender_pid.clone(),
        );
        let to = Term::pid(local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            recvr_pid.clone(),
        ));
        bif_seq_trace_2_inner(
            &sender,
            atom("send"),
            atom("true"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        bif_seq_trace_2_inner(
            &sender,
            atom("label"),
            Term::int(1),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        table
            .deliver_send(&sender_pid, &to, &Term::int(1), false)
            .unwrap();
        let token = table
            .get(&sender_pid)
            .and_then(|p| p.flags.seq_trace_token.clone())
            .unwrap();
        // Should be a silent no-op (no tracer, nothing to deliver).
        emit_seq_trace_send(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &token,
            &sender_pid,
            to,
            Term::int(1),
        );
        // recvr got the message but no tracer exists to receive an event.
        assert_eq!(table.get(&recvr_pid).unwrap().inbox.message_len(), 1);
    }

    #[test]
    fn receive_event_shape_matches_otp() {
        let _g = SEQ_EVENT_GUARD.lock().unwrap();
        let _clear = ClearTracerOnDrop;

        let atom_table = Arc::new(AtomTable::default());
        let mut table = table_in_fresh_domain(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());
        let tracer_pid = table.spawn(SpawnOpts::default());
        let tracer = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            tracer_pid.clone(),
        );
        set_system_seq_tracer(Some(tracer));

        let sender = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            sender_pid.clone(),
        );
        let to = Term::pid(local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            recvr_pid.clone(),
        ));
        // sender: label=5, send+receive flags on so the propagated token keeps them.
        bif_seq_trace_2_inner(
            &sender,
            atom("label"),
            Term::int(5),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        bif_seq_trace_2_inner(
            &sender,
            atom("receive"),
            atom("true"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        table
            .deliver_send(&sender_pid, &to, &Term::int(77), false)
            .unwrap();

        // Receiver consumes the message; the RECEIVE event reads the token AS
        // IT ARRIVED (captured before `apply_inbound_seq_trace_token` mutates
        // its lastcnt), mirroring `op_remove_message`.
        let recv_proc = table.get_mut(&recvr_pid).unwrap();
        let arrived = recv_proc.consume_current_message_token().unwrap();
        recv_proc.apply_inbound_seq_trace_token(arrived.clone());
        emit_seq_trace_receive(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &arrived,
            &recvr_pid,
            Term::int(77),
        );

        let events = table.get(&tracer_pid).unwrap().inbox.peek_all();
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
        let mut table = table_in_fresh_domain(atom_table);
        let caller_pid = table.spawn(SpawnOpts::default());
        let tracer_pid = table.spawn(SpawnOpts::default());
        let tracer = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            tracer_pid.clone(),
        );
        set_system_seq_tracer(Some(tracer));

        let caller = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            caller_pid.clone(),
        );
        bif_seq_trace_2_inner(
            &caller,
            atom("label"),
            Term::int(13),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        bif_seq_trace_2_inner(
            &caller,
            atom("print"),
            atom("true"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();

        let fired = bif_seq_trace_print_1_inner(
            &caller,
            atom("hello"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(matches!(fired.view(), ReprView::Atom(a) if a.atom().as_str() == "true"));

        let events = table.get(&tracer_pid).unwrap().inbox.peek_all();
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
        let mut table = table_in_fresh_domain(atom_table);
        let caller_pid = table.spawn(SpawnOpts::default());
        let caller = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            caller_pid.clone(),
        );
        // No token at all -> false (OTP have_no_seqtrace).
        let r = bif_seq_trace_print_1_inner(
            &caller,
            atom("x"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "false"));
    }

    #[test]
    fn timestamp_flag_appends_4th_element() {
        let _g = SEQ_EVENT_GUARD.lock().unwrap();
        let _clear = ClearTracerOnDrop;

        let atom_table = Arc::new(AtomTable::default());
        let mut table = table_in_fresh_domain(atom_table);
        let sender_pid = table.spawn(SpawnOpts::default());
        let recvr_pid = table.spawn(SpawnOpts::default());
        let tracer_pid = table.spawn(SpawnOpts::default());
        let tracer = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            tracer_pid.clone(),
        );
        set_system_seq_tracer(Some(tracer));

        let sender = local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            sender_pid.clone(),
        );
        let to = Term::pid(local_pid(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            recvr_pid.clone(),
        ));
        bif_seq_trace_2_inner(
            &sender,
            atom("send"),
            atom("true"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        bif_seq_trace_2_inner(
            &sender,
            atom("timestamp"),
            atom("true"),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        table
            .deliver_send(&sender_pid, &to, &Term::int(1), false)
            .unwrap();
        let token = table
            .get(&sender_pid)
            .and_then(|p| p.flags.seq_trace_token.clone())
            .unwrap();
        emit_seq_trace_send(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &token,
            &sender_pid,
            to,
            Term::int(1),
        );

        let events = table.get(&tracer_pid).unwrap().inbox.peek_all();
        let ReprView::Tuple(top) = events[0].view() else {
            panic!()
        };
        // {seq_trace, Label, Info, Timestamp} -- 4 elements under a TS flag.
        assert_eq!(top.len(), 4, "timestamp form is a 4-tuple");
        // OTP `timestamp` flag -> {MegaSecs, Secs, MicroSecs} 3-tuple.
        assert!(matches!(top[3].view(), ReprView::Tuple(ts) if ts.len() == 3));
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_tests {
    use super::{
        SELECTED_SEQ_TRACE_MONOTONIC_TIMESTAMP, SELECTED_SEQ_TRACE_RECEIVE,
        SELECTED_SEQ_TRACE_STRICT_MONOTONIC_TIMESTAMP, SELECTED_SEQ_TRACE_TIMESTAMP,
        selected_timestamp_type,
    };
    use dreamvm_trace::flags::{TRACE_TS_MONOTONIC, TRACE_TS_NOW, TRACE_TS_STRICT_MONOTONIC};

    #[test]
    fn selected_timestamp_mapping_preserves_token_precedence() {
        assert_eq!(selected_timestamp_type(SELECTED_SEQ_TRACE_RECEIVE), 0);
        assert_eq!(
            selected_timestamp_type(SELECTED_SEQ_TRACE_MONOTONIC_TIMESTAMP),
            TRACE_TS_MONOTONIC
        );
        assert_eq!(
            selected_timestamp_type(SELECTED_SEQ_TRACE_STRICT_MONOTONIC_TIMESTAMP),
            TRACE_TS_STRICT_MONOTONIC
        );
        assert_eq!(
            selected_timestamp_type(SELECTED_SEQ_TRACE_TIMESTAMP),
            TRACE_TS_NOW
        );
        assert_eq!(
            selected_timestamp_type(
                SELECTED_SEQ_TRACE_TIMESTAMP
                    | SELECTED_SEQ_TRACE_STRICT_MONOTONIC_TIMESTAMP
                    | SELECTED_SEQ_TRACE_MONOTONIC_TIMESTAMP
            ),
            TRACE_TS_NOW
        );
    }
}
