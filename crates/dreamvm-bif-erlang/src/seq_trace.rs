//! Sequential-trace token configuration, reads, and message events.
//!
//! Set a label to identify related messages, then read the current value:
//!
//! ```text
//! erlang:seq_trace(label, {job, 42}),
//! erlang:seq_trace_info(label). % {label, {job, 42}}
//! ```
//!
//! Labels accept arbitrary terms. `seq_trace/2` validates the component and
//! value before creating a token, and returns the component's previous value.
//! A fresh process answers label `0`, flag `false`, or serial `{0,0}` on its
//! first valid setter. Serial setters accept two signed OTP small integers.
//! Timestamp flags are independent; setting one does not clear the others.
//!
//! `seq_trace_info/1` does not create a token. Without a token, flag reads
//! return `{Flag,false}` and label or serial reads return `[]`. Clearing
//! `sequential_trace_token` with `[]` returns the prior whole token and keeps
//! the process counters. A later setter uses the retained last count when
//! creating its new token.
//!
//! Message sends advance the unsigned process counter and expose its signed
//! sixty-bit value in the token. A receiving process installs the message's
//! token, including its arbitrary label. Distribution carries the standard
//! `{Flags,Label,Serial,Sender,LastCnt}` tuple on the traced message opcodes;
//! private reset stamps do not change that tuple.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_flag(name: &str) -> Option<dreamvm_process::SeqTraceFlag> {
    use dreamvm_process::SeqTraceFlag as Flag;
    Some(match name {
        "send" => Flag::Send,
        "receive" => Flag::Receive,
        "print" => Flag::Print,
        "timestamp" => Flag::Timestamp,
        "monotonic_timestamp" => Flag::MonotonicTimestamp,
        "strict_monotonic_timestamp" => Flag::StrictMonotonicTimestamp,
        _ => return None,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_projection<T>(
    result: Result<T, dreamvm_term::RegionSetTermProjectionRejection>,
) -> Result<T, dreamvm_bif_traits::ExceptionSpec> {
    result.map_err(|error| match error {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => dreamvm_bif_traits::ExceptionSpec::SystemLimit,
        _ => dreamvm_bif_traits::ExceptionSpec::RustPanic,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_operation(
    args: dreamvm_bif_traits::BifArgs<'_>,
    write: bool,
) -> Result<
    dreamvm_process::process_bif::SelectedSeqTraceOperation,
    dreamvm_bif_traits::ExceptionSpec,
> {
    use dreamvm_bif_traits::ExceptionSpec;
    use dreamvm_process::process_bif::{
        SelectedSeqTraceItem as Item, SelectedSeqTraceOperation as Operation,
    };
    let name = args
        .with_term_ref(0, |value| value.as_atom())
        .map_err(|_| ExceptionSpec::RustPanic)?;
    let name = selected_projection(name)?
        .ok_or(ExceptionSpec::Badarg)?;
    if !write {
        return Ok(Operation::Info(match name.as_str() {
            "label" => Item::Label,
            "serial" => Item::Serial,
            "spawn" => Item::Spawn,
            name => Item::Flag(selected_flag(name).ok_or(ExceptionSpec::Badarg)?),
        }));
    }
    args.with_term_ref(1, |value| {
        Ok(match name.as_str() {
            "label" => Operation::SetLabel { value_argument: 1 },
            "sequential_trace_token" if value.is_nil() => Operation::Clear,
            "serial" => {
                if selected_projection(value.tuple_arity())? != Some(2) {
                    return Err(ExceptionSpec::Badarg);
                }
                let read = |index| {
                    selected_projection(value.with_tuple_element(index, |child| child.as_small()))?
                        .flatten()
                        .filter(|value| (-(1_i64 << 59)..=(1_i64 << 59) - 1).contains(value))
                        .ok_or(ExceptionSpec::Badarg)
                };
                Operation::SetSerial {
                    previous: read(0)?,
                    current: read(1)?,
                }
            }
            name => {
                let flag = selected_flag(name).ok_or(ExceptionSpec::Badarg)?;
                let atom = selected_projection(value.as_atom())?
                    .ok_or(ExceptionSpec::Badarg)?;
                let value = match atom.as_str() {
                    "true" => true,
                    "false" => false,
                    _ => return Err(ExceptionSpec::Badarg),
                };
                Operation::SetFlag(flag, value)
            }
        })
    })
    .map_err(|_| ExceptionSpec::RustPanic)?
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_token_call<'call>(
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
    write: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let operation = match selected_operation(args, write) {
        Ok(operation) => operation,
        Err(exception) => {
            return call
                .raise(exception)
                .expect("token validation preserves its exception seat");
        }
    };
    let outcome = call
        .return_atom(args, erly_symbols::Atom::known("ok"))
        .unwrap_or_else(|_| {
            call.raise(dreamvm_bif_traits::ExceptionSpec::SystemLimit)
                .expect("token preparation preserves its exception seat")
        });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_seq_trace(operation)
            .expect("one token operation per direct call");
    }
    outcome
}

/// Set a sequential-trace component and return its previous value.
///
/// Labels accept arbitrary terms. Serial components must be two signed OTP
/// small integers. Clearing `sequential_trace_token` returns the prior whole
/// token while preserving the process's counters.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "seq_trace",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_seq_trace_2_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_token_call(call, args, process, true)
}

/// Read a sequential-trace component without creating a token.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "seq_trace_info",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_seq_trace_info_1_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_token_call(call, args, process, false)
}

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

/// Encode a `serial` value as `{Prev, Curr}` tuple.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn serial_tuple(prev: i64, curr: i64) -> Term {
    Term::tuple(vec![Term::int(prev), Term::int(curr)])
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
    if !token.is_current() {
        return None;
    }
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
        )
        .with_generation(generation),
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
    if !token.is_current() {
        return Ok(None);
    }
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
        )
        .with_generation(generation),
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
