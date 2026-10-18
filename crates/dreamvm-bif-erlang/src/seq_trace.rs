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
//! Print calls return true and advance an active token even with printing
//! disabled or no system tracer. The print flag controls event emission.
//! The two-argument form uses exact arbitrary-label equality; a mismatch
//! returns false without advancing the counter.
//!
//! Message sends advance the unsigned process counter and expose its signed
//! sixty-bit value in the token. A receiving process installs the message's
//! token, including its arbitrary label. Distribution carries the standard
//! `{Flags,Label,Serial,Sender,LastCnt}` tuple on the traced message opcodes;
//! private reset stamps do not change that tuple.

use dreamvm_process::{
    OwnedSeqTraceToken, ResidentSeqTraceReceiveRecipe, ResidentSeqTraceSendRecipe,
};

use dreamvm_term::OwnedTerm;
use dreamvm_term::Pid;

use crate::vm_registries::VmRegistries;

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

fn selected_projection<T>(
    result: Result<T, dreamvm_term::RegionSetTermProjectionRejection>,
) -> Result<T, dreamvm_bif_traits::ExceptionSpec> {
    result.map_err(|error| match error {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
            dreamvm_bif_traits::ExceptionSpec::SystemLimit
        }
        _ => dreamvm_bif_traits::ExceptionSpec::RustPanic,
    })
}

/// Validate one token component operation through its exact lexical arguments.
#[doc(hidden)]
pub fn selected_seq_trace_operation(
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
    let name = selected_projection(name)?.ok_or(ExceptionSpec::Badarg)?;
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
                let atom = selected_projection(value.as_atom())?.ok_or(ExceptionSpec::Badarg)?;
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

fn selected_token_call<'call>(
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
    write: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let operation = match selected_seq_trace_operation(args, write) {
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

fn selected_print_call<'call>(
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
    matched: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let outcome = call
        .return_atom(args, erly_symbols::Atom::known("ok"))
        .unwrap_or_else(|_| {
            call.raise(dreamvm_bif_traits::ExceptionSpec::SystemLimit)
                .expect("print retains its exception seat")
        });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_seq_trace(
                dreamvm_process::process_bif::SelectedSeqTraceOperation::Print {
                    match_label_argument: matched.then_some(0),
                    message_argument: usize::from(matched),
                },
            )
            .expect("one print operation per direct call");
    }
    outcome
}

/// Advance an active sequential token and print an arbitrary term.
///
/// Returns true whenever a token exists, even if its print flag is disabled
/// or no system tracer is installed. Without a token, returns false.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "seq_trace_print",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_seq_trace_print_1_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_print_call(call, args, process, false)
}

/// Print only when the arbitrary label equals the current label with `=:=`.
///
/// A mismatch returns false and preserves the serial. A match advances the
/// serial and returns true; the print flag controls event emission.

#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "seq_trace_print",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_seq_trace_print_2_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut dreamvm_bif_traits::NativeCall<'call>,
    args: dreamvm_bif_traits::BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_print_call(call, args, process, true)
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

const SELECTED_SEQ_TRACE_SEND: i64 = 0x01;

const SELECTED_SEQ_TRACE_RECEIVE: i64 = 0x02;

const SELECTED_SEQ_TRACE_TIMESTAMP: i64 = 0x08;

const SELECTED_SEQ_TRACE_STRICT_MONOTONIC_TIMESTAMP: i64 = 0x10;

const SELECTED_SEQ_TRACE_MONOTONIC_TIMESTAMP: i64 = 0x20;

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

/// Select print output against the exact VM while preserving both arbitrary roots.
#[doc(hidden)]
pub fn prepare_selected_print_event(
    sender: &Pid,
    tracer: Pid,
    message: OwnedTerm,
    label: OwnedTerm,
    metadata: &dreamvm_process::inbox::ResidentSeqTraceMetadata,
    generation: Option<dreamvm_process::SeqTraceGenerationStamp>,
) -> Option<(Pid, ResidentSeqTraceReceiveRecipe)> {
    if generation.as_ref().is_some_and(|stamp| !stamp.is_current())
        || !metadata.selected_flag(dreamvm_process::SeqTraceFlag::Print)
    {
        return None;
    }
    let (last_count, serial) = metadata.selected_serial_pair();
    let timestamp = dreamvm_trace::message::snapshot_timestamp(selected_timestamp_type(
        metadata.selected_flag_bits(),
    ));
    Some((
        tracer,
        ResidentSeqTraceReceiveRecipe::new_print(
            message,
            label,
            last_count,
            serial,
            sender.clone().into(),
            timestamp,
        )
        .with_generation(generation),
    ))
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
#[doc(hidden)]
pub fn prepare_selected_receive_event(
    vm: &VmRegistries,
    receiver: &Pid,
    message: OwnedTerm,
    token: OwnedSeqTraceToken,
) -> Option<(Pid, ResidentSeqTraceReceiveRecipe)> {
    prepare_selected_receive_event_for(vm, receiver.clone().into(), message, token)
}

/// Select an original process- or node-attributed receive event.
/// Distributed-spawn refusal is attributed to the receiving node in OTP.
#[doc(hidden)]
pub fn prepare_selected_receive_event_for(
    vm: &VmRegistries,
    receiver: dreamvm_resources::SeqTraceSender,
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
            message, label, last_count, serial, sender, receiver, timestamp,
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
#[doc(hidden)]
#[allow(
    clippy::result_large_err,
    reason = "rejection returns the exact message and token owners without allocating"
)]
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

#[cfg(test)]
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
