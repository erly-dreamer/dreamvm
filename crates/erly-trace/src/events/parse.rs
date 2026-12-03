//! Event parsing: `erly_etf::Term` -> `TraceEvent`.

use erly_etf::{Term, TermDescription, describe_term};
use erly_symbols::{Atom, NodeName, Pid};

use crate::events::error::TraceError;
use crate::events::event::{
    ExceptionClass, GcInfo, PortRunningWhat, ReceiveMessage, SendTarget, SeqEndpoint, SeqLabel,
    SeqSerial, SeqTraceInfo, SeqTraceMessage, Timestamp, TraceEvent, TraceEventKind, TraceMessage,
    Tracee,
};
use erly_symbols::Mfa;

/// Decode a single `erly_etf::Term` into a typed `TraceEvent`.
pub fn parse_event(term: Term) -> Result<TraceEvent, TraceError> {
    let tuple = match &term {
        Term::Tuple(els) => els,
        _ => return Err(unknown_trace_shape(&term)),
    };

    if tuple.is_empty() {
        return Err(unknown_trace_shape(&term));
    }

    let tag_atom = match &tuple[0] {
        Term::Atom(a) => a.as_str(),
        _ => return Err(unknown_trace_shape(&term)),
    };

    match tag_atom {
        "trace" => parse_trace(term, false),
        "trace_ts" => parse_trace(term, true),
        "drop" => parse_drop(term),
        "seq_trace" => parse_seq_trace(term),
        _ => Err(unknown_trace_shape(&term)),
    }
}

/// Decode a non-negative integer at `idx` when the payload extends past
/// it, for tags whose only defined extra element is the scheduler id.
///
/// The `scheduler_id` trace flag appends the scheduler number after the
/// tag payload (and after the optional match-spec result, which applies
/// only to the call/send/'receive' tags), so anything else in this slot
/// is not stock output.
fn trailing_u32_at(
    tuple: &[Term],
    payload_end: usize,
    idx: usize,
) -> Result<Option<u32>, TraceError> {
    if payload_end <= idx {
        return Ok(None);
    }
    match term_to_u32(&tuple[idx]) {
        Ok(n) => Ok(Some(n)),
        Err(TermConvertError::NotInteger) => Err(unknown_trace_shape(&tuple[idx])),
        Err(TermConvertError::Overflow(desc)) => Err(TraceError::IntegerOverflow {
            context: "scheduler_id",
            term: desc,
        }),
    }
}

/// Decode the optional scheduler-id tail for tags that cannot carry a
/// match-spec result: the payload is `[core elements..., scheduler id?]`
/// and nothing else is defined.
fn tag_scheduler_id(
    tuple: &[Term],
    payload_end: usize,
    core_end: usize,
) -> Result<Option<u32>, TraceError> {
    match payload_end.checked_sub(core_end) {
        Some(0) => Ok(None),
        Some(1) => trailing_u32_at(tuple, payload_end, core_end),
        _ => Err(unknown_trace_shape(
            tuple.get(core_end).unwrap_or(&Term::Nil),
        )),
    }
}

fn unknown_trace_shape(term: &Term) -> TraceError {
    TraceError::UnknownTraceShape {
        term: describe_term(term),
    }
}

fn parse_drop(term: Term) -> Result<TraceEvent, TraceError> {
    // {drop, N}
    if let Term::Tuple(ref els) = term
        && els.len() == 2
    {
        // A non-integer N is a shape mismatch (caller can retry with a
        // different parser); an overflowing N is a typed integer error
        // worth surfacing to the caller rather than silently truncated.
        match term_to_u32(&els[1]) {
            Ok(n) => return Ok(TraceEvent::Drop(n)),
            Err(TermConvertError::NotInteger) => {
                return Err(unknown_trace_shape(&term));
            }
            Err(TermConvertError::Overflow(desc)) => {
                return Err(TraceError::IntegerOverflow {
                    context: "drop count",
                    term: desc,
                });
            }
        }
    }
    Err(unknown_trace_shape(&term))
}

fn parse_trace(mut term: Term, has_ts: bool) -> Result<TraceEvent, TraceError> {
    let mut tuple = match &mut term {
        Term::Tuple(els) => std::mem::take(els),
        _ => return Err(unknown_trace_shape(&term)),
    };

    // Every supported OTP trace tag carries at least one payload element.
    // `trace_ts` adds a trailing timestamp, so its minimum tuple arity is 5
    // while an untimestamped `trace` tuple has a minimum arity of 4.
    let minimum_arity = if has_ts { 5 } else { 4 };
    if tuple.len() < minimum_arity {
        return Err(TraceError::InvalidTagPayload {
            tag: if has_ts { "trace_ts" } else { "trace" },
            detail: "tuple too short",
        });
    }

    // element[1]: tracee (pid or port)
    let tracee = term_to_tracee(&tuple[1])?;

    // element[2]: tag atom
    let tag = match &tuple[2] {
        Term::Atom(a) => a.clone(),
        _ => {
            return Err(TraceError::InvalidTagPayload {
                tag: if has_ts { "trace_ts" } else { "trace" },
                detail: "element[2] is not an atom",
            });
        }
    };

    // Timestamp is the last element when has_ts is true.
    let timestamp = if has_ts {
        let ts_term = &tuple[tuple.len() - 1];
        Some(parse_timestamp(ts_term)?)
    } else {
        None
    };

    // Payload elements: tuple[3..] (excluding last if has_ts).
    // payload_end is the exclusive upper bound of payload indices.
    let payload_end = if has_ts { tuple.len() - 1 } else { tuple.len() };
    // payload slice: elements at indices 3..payload_end
    let payload_len = payload_end.saturating_sub(3);

    // Whether a trailing element is a scheduler id or a match-spec
    // result is per-tag knowledge (only call/send/'receive' run match
    // specs), so the trailing layout is table-driven: see `extra_layout`.
    let event = parse_tag_payload(&tag, &mut tuple, &tracee, payload_len, payload_end)?;
    let scheduler_id = decode_scheduler_id(tag.as_str(), &tuple, payload_end)?;

    Ok(TraceEvent::Trace(TraceMessage {
        tracee,
        timestamp,
        event,
        scheduler_id,
    }))
}

/// Trailing-element layout after a tag's core payload.
///
/// The tracer NIF appends the optional match-spec result, then the
/// optional scheduler id, then the timestamp
/// (erts/emulator/nifs/common/erl_tracer_nif.c). Match specifications
/// run only for the call/send/'receive' tags (OTP `erlang:trace/3`
/// docs: "a match specification (applicable only for call, send, and
/// 'receive' tracing)"), so for every other tag the sole possible extra
/// element is the scheduler id, and more than one trailing element is
/// not stock output.
enum ExtraLayout {
    /// `[core..., match-spec result?, scheduler id?]`. `core_end` is the
    /// exclusive bound of the core payload (the match-spec slot), and
    /// `max_end` the exclusive bound including both optional elements.
    Pam { core_end: usize, max_end: usize },
    /// `[core..., scheduler id?]`.
    Plain { core_end: usize },
}

fn extra_layout(tag: &str) -> ExtraLayout {
    match tag {
        "send" | "send_to_non_existing_process" => ExtraLayout::Pam {
            core_end: 5,
            max_end: 7,
        },
        "receive" | "call" => ExtraLayout::Pam {
            core_end: 4,
            max_end: 6,
        },
        "return_from" | "exception_from" | "spawn" | "spawned" | "open" => {
            ExtraLayout::Plain { core_end: 5 }
        }
        // return_to, link family, exit, register/unregister, closed,
        // in/out family, gc family.
        _ => ExtraLayout::Plain { core_end: 4 },
    }
}

/// Decode the trailing scheduler id according to the tag's layout.
fn decode_scheduler_id(
    tag: &str,
    tuple: &[Term],
    payload_end: usize,
) -> Result<Option<u32>, TraceError> {
    match extra_layout(tag) {
        ExtraLayout::Plain { core_end } => tag_scheduler_id(tuple, payload_end, core_end),
        ExtraLayout::Pam { core_end, max_end } => {
            if payload_end > max_end {
                return Err(unknown_trace_shape(
                    tuple.get(core_end + 1).unwrap_or(&Term::Nil),
                ));
            }
            if payload_end > core_end + 1 {
                trailing_u32_at(tuple, payload_end, core_end + 1)
            } else {
                // A lone extra element is wire-ambiguous between the
                // match-spec result and a scheduler id; it is kept in the
                // match-spec slot, matching the no-scheduler-id reading.
                Ok(None)
            }
        }
    }
}

fn parse_timestamp(term: &Term) -> Result<Timestamp, TraceError> {
    match term {
        Term::SmallInteger(n) => Ok(Timestamp::Monotonic(*n as i64)),
        Term::Integer(n) => Ok(Timestamp::Monotonic(*n as i64)),
        Term::BigInt(b) => {
            // Convert BigInt to i64 for Monotonic. Reasonable for monotonic
            // timestamps in practice (unlikely to exceed i64 range); fail
            // loud if a value ever does rather than silently truncate.
            let val = bigint_to_i64(b).ok_or_else(|| TraceError::IntegerOverflow {
                context: "timestamp monotonic component",
                term: describe_term(term),
            })?;
            Ok(Timestamp::Monotonic(val))
        }
        Term::Tuple(els) if els.len() == 3 => {
            // {MegaSec, Sec, MicroSec} -- NowStyle
            let mega = term_to_u32_with_context(
                &els[0],
                "timestamp",
                "MegaSec not an integer",
                "timestamp MegaSec component",
            )?;
            let sec = term_to_u32_with_context(
                &els[1],
                "timestamp",
                "Sec not an integer",
                "timestamp Sec component",
            )?;
            let micro = term_to_u32_with_context(
                &els[2],
                "timestamp",
                "MicroSec not an integer",
                "timestamp MicroSec component",
            )?;
            Ok(Timestamp::NowStyle {
                mega_seconds: mega,
                seconds: sec,
                micro_seconds: micro,
            })
        }
        Term::Tuple(els) if els.len() == 2 => {
            // {MonotonicTime, UniqueInteger} -- StrictMonotonic.
            //
            // BigInt overflow at either component surfaces as
            // `IntegerOverflow` so callers retain the "value did not
            // fit i64" signal rather than seeing it flattened into the
            // generic "monotonic component not an integer" detail.
            let mono = parse_strict_monotonic_i64(
                &els[0],
                "monotonic component not an integer",
                "timestamp StrictMonotonic monotonic component",
            )?;
            let unique = parse_strict_monotonic_i64(
                &els[1],
                "unique component not an integer",
                "timestamp StrictMonotonic unique component",
            )?;
            Ok(Timestamp::StrictMonotonic {
                monotonic: mono,
                unique,
            })
        }
        _ => Err(TraceError::InvalidTagPayload {
            tag: "timestamp",
            detail: "unrecognised timestamp shape",
        }),
    }
}

fn parse_tag_payload(
    tag: &Atom,
    tuple: &mut [Term],
    tracee: &Tracee,
    payload_len: usize,
    payload_end: usize,
) -> Result<TraceEventKind, TraceError> {
    // Payload values that survive in the typed event move out of the owned
    // tuple. `Term::Nil` is only a temporary replacement in a tuple discarded
    // after projection.
    macro_rules! el {
        ($idx:expr) => {
            if $idx < payload_end {
                Some(&tuple[$idx])
            } else {
                None
            }
        };
    }
    macro_rules! take_el {
        ($idx:expr) => {
            if $idx < payload_end {
                Some(std::mem::replace(&mut tuple[$idx], Term::Nil))
            } else {
                None
            }
        };
    }

    match tag.as_str() {
        // -- send group --
        // Optional trailing elements: match-spec result, then scheduler id
        // (erl_tracer_nif.c); the layout bounds are enforced centrally in
        // `parse_trace` via `extra_layout`.
        "send" => {
            // 5-element: {trace, Pid, send, Msg, To}
            // 6-element: {trace, Pid, send, Msg, To, PamOrScheduler}
            // 7-element: {trace, Pid, send, Msg, To, Pam, SchedulerId}
            if payload_len < 2 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "send",
                    detail: "expected at least 2 payload elements",
                });
            }
            let to = parse_send_target(el!(4).unwrap())?;
            let message = take_el!(3).unwrap();
            // Index 5 is the match-spec result slot; a lone element is
            // wire-ambiguous with a scheduler id and is kept as the
            // match-spec result, matching the no-scheduler-id reading.
            let pam_result = take_el!(5);
            Ok(TraceEventKind::Send {
                message,
                to,
                pam_result,
            })
        }

        "send_to_non_existing_process" => {
            if payload_len < 2 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "send_to_non_existing_process",
                    detail: "expected at least 2 payload elements",
                });
            }
            let to = parse_send_target(el!(4).unwrap())?;
            let message = take_el!(3).unwrap();
            let pam_result = take_el!(5);
            Ok(TraceEventKind::SendToNonExistingProcess {
                message,
                to,
                pam_result,
            })
        }

        // -- receive group --
        "receive" => {
            if payload_len < 1 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "receive",
                    detail: "expected at least 1 payload element",
                });
            }
            let message = if payload_len == 1 {
                // 4-element tuple: no PAM discriminator.
                if matches!(el!(3), Some(Term::Atom(a)) if a.as_str() == "timeout") {
                    ReceiveMessage::UndiscriminatedTimeoutAtom
                } else {
                    ReceiveMessage::Arrived(take_el!(3).unwrap())
                }
            } else {
                // 5-element tuple: PAM result is the Node element from the
                // match-spec head [Node, Sender, Msg]. The after-N timeout
                // path is uniquely identified by BOTH:
                //   Node == atom("clock_service") AND Msg == atom("timeout")
                // Using both conditions rules out clock_service-originated
                // time-offset monitor messages, which carry a structured
                // 5-tuple as Msg, not the bare timeout atom. The 6-element
                // tuple additionally carries the scheduler id after the
                // PAM result; the discriminator reads the same slots.
                let is_timeout = matches!(el!(3), Some(Term::Atom(a)) if a.as_str() == "timeout");
                let from_clock_service =
                    matches!(el!(4), Some(Term::Atom(a)) if a.as_str() == "clock_service");
                if from_clock_service && is_timeout {
                    ReceiveMessage::TimeoutBranch
                } else {
                    ReceiveMessage::Arrived(take_el!(3).unwrap())
                }
            };
            // Keep the raw match-spec output: with the standard capture spec
            // it is sender evidence, but only the capture policy that
            // produced the trace decides that.
            let pam_result = take_el!(4);
            Ok(TraceEventKind::Receive {
                message,
                pam_result,
            })
        }

        // -- call group --
        "call" => {
            // {trace, Pid, call, MFA} or {trace, Pid, call, MFA, Extra}
            if payload_len < 1 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "call",
                    detail: "expected at least 1 payload element",
                });
            }
            let (mfa, args) = parse_mfa_with_args(&mut tuple[3], "call")?;
            let extra = if payload_len >= 2 { take_el!(4) } else { None };
            Ok(TraceEventKind::Call { mfa, args, extra })
        }

        "return_to" => {
            if payload_len < 1 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "return_to",
                    detail: "expected at least 1 payload element",
                });
            }
            let mfa_term = el!(3).unwrap();
            // atom `undefined` means the return PC could not be resolved
            // (BIF returns, fun exits, NIF returns). See erl_trace.c:1046.
            let mfa = if matches!(mfa_term, Term::Atom(a) if a.as_str() == "undefined") {
                None
            } else {
                Some(parse_mfa_arity_only(mfa_term, "return_to")?)
            };
            Ok(TraceEventKind::ReturnTo { mfa })
        }

        "return_from" => {
            if payload_len < 2 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "return_from",
                    detail: "expected at least 2 payload elements",
                });
            }
            let mfa = parse_mfa_arity_only(el!(3).unwrap(), "return_from")?;
            let return_value = take_el!(4).unwrap();
            Ok(TraceEventKind::ReturnFrom { mfa, return_value })
        }

        "exception_from" => {
            if payload_len < 2 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "exception_from",
                    detail: "expected at least 2 payload elements",
                });
            }
            let mfa = parse_mfa_arity_only(el!(3).unwrap(), "exception_from")?;
            let (class, value) = parse_exception_class_val(&mut tuple[4])?;
            Ok(TraceEventKind::ExceptionFrom { mfa, class, value })
        }

        // -- procs / ports group: link, unlink, getting_linked, getting_unlinked
        //
        // Tracee context determines direction; for pid-tracee branches the target
        // can be either a pid (process-to-process) or a port (process-to-port).
        // Port-tracee branches always have a pid target.
        "link" => {
            if payload_len < 1 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "link",
                    detail: "expected at least 1 payload element",
                });
            }
            match tracee {
                Tracee::Pid(_) => match el!(3).unwrap() {
                    Term::Pid(p) => Ok(TraceEventKind::Link { to: p.clone() }),
                    Term::Port(p) => Ok(TraceEventKind::LinkPort { to: p.clone() }),
                    _ => Err(TraceError::InvalidTagPayload {
                        tag: "link",
                        detail: "target is not a pid or port",
                    }),
                },
                Tracee::Port(_) => {
                    let to = term_to_pid(el!(3).unwrap())?;
                    Ok(TraceEventKind::PortLink { to })
                }
            }
        }

        "unlink" => {
            if payload_len < 1 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "unlink",
                    detail: "expected at least 1 payload element",
                });
            }
            match tracee {
                Tracee::Pid(_) => match el!(3).unwrap() {
                    Term::Pid(p) => Ok(TraceEventKind::Unlink { to: p.clone() }),
                    Term::Port(p) => Ok(TraceEventKind::UnlinkPort { to: p.clone() }),
                    _ => Err(TraceError::InvalidTagPayload {
                        tag: "unlink",
                        detail: "target is not a pid or port",
                    }),
                },
                Tracee::Port(_) => {
                    let to = term_to_pid(el!(3).unwrap())?;
                    Ok(TraceEventKind::PortUnlink { to })
                }
            }
        }

        "getting_linked" => {
            if payload_len < 1 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "getting_linked",
                    detail: "expected at least 1 payload element",
                });
            }
            match tracee {
                Tracee::Pid(_) => match el!(3).unwrap() {
                    Term::Pid(p) => Ok(TraceEventKind::GettingLinked { from: p.clone() }),
                    Term::Port(p) => Ok(TraceEventKind::GettingLinkedPort { from: p.clone() }),
                    _ => Err(TraceError::InvalidTagPayload {
                        tag: "getting_linked",
                        detail: "from is not a pid or port",
                    }),
                },
                Tracee::Port(_) => {
                    let from = term_to_pid(el!(3).unwrap())?;
                    Ok(TraceEventKind::PortGettingLinked { from })
                }
            }
        }

        "getting_unlinked" => {
            if payload_len < 1 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "getting_unlinked",
                    detail: "expected at least 1 payload element",
                });
            }
            match tracee {
                Tracee::Pid(_) => match el!(3).unwrap() {
                    Term::Pid(p) => Ok(TraceEventKind::GettingUnlinked { from: p.clone() }),
                    Term::Port(p) => Ok(TraceEventKind::GettingUnlinkedPort { from: p.clone() }),
                    _ => Err(TraceError::InvalidTagPayload {
                        tag: "getting_unlinked",
                        detail: "from is not a pid or port",
                    }),
                },
                Tracee::Port(_) => {
                    let from = term_to_pid(el!(3).unwrap())?;
                    Ok(TraceEventKind::PortGettingUnlinked { from })
                }
            }
        }

        // -- procs group --
        "spawn" => {
            if payload_len < 2 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "spawn",
                    detail: "expected at least 2 payload elements",
                });
            }
            let child = term_to_pid(el!(3).unwrap())?;
            let (mfa, args) = parse_mfa_with_args(&mut tuple[4], "spawn")?;
            Ok(TraceEventKind::Spawn { child, mfa, args })
        }

        "spawned" => {
            if payload_len < 2 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "spawned",
                    detail: "expected at least 2 payload elements",
                });
            }
            let parent = term_to_pid(el!(3).unwrap())?;
            let (mfa, args) = parse_mfa_with_args(&mut tuple[4], "spawned")?;
            Ok(TraceEventKind::Spawned { parent, mfa, args })
        }

        "exit" => {
            if payload_len < 1 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "exit",
                    detail: "expected at least 1 payload element",
                });
            }
            let reason = take_el!(3).unwrap();
            Ok(TraceEventKind::Exit { reason })
        }

        "register" => {
            if payload_len < 1 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "register",
                    detail: "expected at least 1 payload element",
                });
            }
            let name = term_to_atom(el!(3).unwrap()).ok_or(TraceError::InvalidTagPayload {
                tag: "register",
                detail: "name element is not an atom",
            })?;
            Ok(TraceEventKind::Register { name })
        }

        "unregister" => {
            if payload_len < 1 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "unregister",
                    detail: "expected at least 1 payload element",
                });
            }
            let name = term_to_atom(el!(3).unwrap()).ok_or(TraceError::InvalidTagPayload {
                tag: "unregister",
                detail: "name element is not an atom",
            })?;
            Ok(TraceEventKind::Unregister { name })
        }

        // -- ports group --
        "open" => {
            if payload_len < 2 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "open",
                    detail: "expected at least 2 payload elements",
                });
            }
            let connected_pid = term_to_pid(el!(3).unwrap())?;
            let driver = term_to_atom(el!(4).unwrap()).ok_or(TraceError::InvalidTagPayload {
                tag: "open",
                detail: "driver element is not an atom",
            })?;
            Ok(TraceEventKind::PortOpen {
                connected_pid,
                driver,
            })
        }

        "closed" => {
            if payload_len < 1 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "closed",
                    detail: "expected at least 1 payload element",
                });
            }
            let reason = take_el!(3).unwrap();
            Ok(TraceEventKind::PortClosed { reason })
        }

        // -- running_procs / running_ports group: in, out, in_exiting, out_exiting, out_exited
        "in" => match tracee {
            Tracee::Pid(_) => {
                if payload_len < 1 {
                    return Err(TraceError::InvalidTagPayload {
                        tag: "in",
                        detail: "expected at least 1 payload element",
                    });
                }
                let mfa = parse_optional_mfa(el!(3).unwrap(), "in")?;
                Ok(TraceEventKind::ProcIn { mfa })
            }
            Tracee::Port(_) => {
                if payload_len < 1 {
                    return Err(TraceError::InvalidTagPayload {
                        tag: "in",
                        detail: "expected at least 1 payload element",
                    });
                }
                let what = parse_port_running_what(el!(3).unwrap())?;
                Ok(TraceEventKind::PortIn { what })
            }
        },

        "out" => match tracee {
            Tracee::Pid(_) => {
                if payload_len < 1 {
                    return Err(TraceError::InvalidTagPayload {
                        tag: "out",
                        detail: "expected at least 1 payload element",
                    });
                }
                let mfa = parse_optional_mfa(el!(3).unwrap(), "out")?;
                Ok(TraceEventKind::ProcOut { mfa })
            }
            Tracee::Port(_) => {
                if payload_len < 1 {
                    return Err(TraceError::InvalidTagPayload {
                        tag: "out",
                        detail: "expected at least 1 payload element",
                    });
                }
                let what = parse_port_running_what(el!(3).unwrap())?;
                Ok(TraceEventKind::PortOut { what })
            }
        },

        "in_exiting" => match tracee {
            Tracee::Pid(_) => {
                if payload_len < 1 {
                    return Err(TraceError::InvalidTagPayload {
                        tag: "in_exiting",
                        detail: "expected at least 1 payload element",
                    });
                }
                let mfa = parse_optional_mfa(el!(3).unwrap(), "in_exiting")?;
                Ok(TraceEventKind::ProcInExiting { mfa })
            }
            Tracee::Port(_) => {
                if payload_len < 1 {
                    return Err(TraceError::InvalidTagPayload {
                        tag: "in_exiting",
                        detail: "expected at least 1 payload element",
                    });
                }
                let what = parse_port_running_what(el!(3).unwrap())?;
                Ok(TraceEventKind::PortInExiting { what })
            }
        },

        "out_exiting" => match tracee {
            Tracee::Pid(_) => {
                if payload_len < 1 {
                    return Err(TraceError::InvalidTagPayload {
                        tag: "out_exiting",
                        detail: "expected at least 1 payload element",
                    });
                }
                let mfa = parse_optional_mfa(el!(3).unwrap(), "out_exiting")?;
                Ok(TraceEventKind::ProcOutExiting { mfa })
            }
            Tracee::Port(_) => {
                if payload_len < 1 {
                    return Err(TraceError::InvalidTagPayload {
                        tag: "out_exiting",
                        detail: "expected at least 1 payload element",
                    });
                }
                let what = parse_port_running_what(el!(3).unwrap())?;
                Ok(TraceEventKind::PortOutExiting { what })
            }
        },

        "out_exited" => match tracee {
            Tracee::Pid(_) => {
                if payload_len < 1 {
                    return Err(TraceError::InvalidTagPayload {
                        tag: "out_exited",
                        detail: "expected at least 1 payload element",
                    });
                }
                let mfa = parse_optional_mfa(el!(3).unwrap(), "out_exited")?;
                Ok(TraceEventKind::ProcOutExited { mfa })
            }
            Tracee::Port(_) => {
                if payload_len < 1 {
                    return Err(TraceError::InvalidTagPayload {
                        tag: "out_exited",
                        detail: "expected at least 1 payload element",
                    });
                }
                let what = parse_port_running_what(el!(3).unwrap())?;
                Ok(TraceEventKind::PortOutExited { what })
            }
        },

        // -- gc group --
        "gc_minor_start" => {
            if payload_len < 1 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "gc_minor_start",
                    detail: "expected at least 1 payload element",
                });
            }
            let info = parse_gc_info(&mut tuple[3], "gc_minor_start")?;
            Ok(TraceEventKind::GcMinorStart { info })
        }

        "gc_minor_end" => {
            if payload_len < 1 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "gc_minor_end",
                    detail: "expected at least 1 payload element",
                });
            }
            let info = parse_gc_info(&mut tuple[3], "gc_minor_end")?;
            Ok(TraceEventKind::GcMinorEnd { info })
        }

        "gc_major_start" => {
            if payload_len < 1 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "gc_major_start",
                    detail: "expected at least 1 payload element",
                });
            }
            let info = parse_gc_info(&mut tuple[3], "gc_major_start")?;
            Ok(TraceEventKind::GcMajorStart { info })
        }

        "gc_major_end" => {
            if payload_len < 1 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "gc_major_end",
                    detail: "expected at least 1 payload element",
                });
            }
            let info = parse_gc_info(&mut tuple[3], "gc_major_end")?;
            Ok(TraceEventKind::GcMajorEnd { info })
        }

        // Emitted by reached_max_heap_size() in erl_gc.c:3767 via trace_gc.
        // Not in erl_tracer.erl:207-232; documented in trace.erl:581-586.
        // Requires the garbage_collection flag AND the max_heap_size process flag.
        "gc_max_heap_size" => {
            if payload_len < 1 {
                return Err(TraceError::InvalidTagPayload {
                    tag: "gc_max_heap_size",
                    detail: "expected at least 1 payload element",
                });
            }
            let info = parse_gc_info(&mut tuple[3], "gc_max_heap_size")?;
            Ok(TraceEventKind::GcMaxHeapSize { info })
        }

        _ => Err(TraceError::UnknownTraceTag {
            tag: tag.as_str().to_string(),
        }),
    }
}

fn parse_seq_trace(mut term: Term) -> Result<TraceEvent, TraceError> {
    // {seq_trace, Label, Info} or {seq_trace, Label, Info, Timestamp}
    let mut tuple = match &mut term {
        Term::Tuple(els) => std::mem::take(els),
        _ => return Err(unknown_trace_shape(&term)),
    };

    // OTP's default sequential emitter builds exactly three elements plus
    // an optional timestamp (lib/kernel/src/seq_trace.erl, erl_trace.c);
    // anything beyond that is not stock output and would otherwise be
    // silently dropped from an accepted event.
    if tuple.len() < 3 || tuple.len() > 4 {
        return Err(TraceError::InvalidTagPayload {
            tag: "seq_trace",
            detail: "expected {seq_trace, Label, Info} with optional timestamp",
        });
    }

    // The label is an arbitrary term (lib/kernel/src/seq_trace.erl
    // set_token(label, ...): "The label component is a term"; the small
    // signed integer restriction applied only to pre-OTP-21 nodes).
    let label = SeqLabel(tuple[1].clone());

    let timestamp = if tuple.len() >= 4 {
        Some(parse_timestamp(&tuple[3])?)
    } else {
        None
    };

    let info = parse_seq_trace_info(&mut tuple[2])?;

    Ok(TraceEvent::SeqTrace(SeqTraceMessage {
        label,
        timestamp,
        info,
    }))
}

fn parse_seq_trace_info(term: &mut Term) -> Result<SeqTraceInfo, TraceError> {
    // {send | receive | print, Serial, From, To, Msg}
    // print: {print, Serial, From, _, Info} -- the fourth slot is reserved
    let els = match term {
        Term::Tuple(els) => els,
        _ => {
            return Err(TraceError::InvalidTagPayload {
                tag: "seq_trace_info",
                detail: "info is not a tuple",
            });
        }
    };

    if els.is_empty() {
        return Err(TraceError::InvalidTagPayload {
            tag: "seq_trace_info",
            detail: "info tuple is empty",
        });
    }

    let kind = term_to_atom(&els[0]).ok_or(TraceError::InvalidTagPayload {
        tag: "seq_trace_info",
        detail: "info kind is not an atom",
    })?;

    // OTP's emitter builds exactly five elements for all three kinds
    // (lib/kernel/src/seq_trace.erl, erl_trace.c); extra elements would
    // be silently dropped from an accepted event.
    if els.len() != 5 {
        return Err(TraceError::InvalidTagPayload {
            tag: "seq_trace_info",
            detail: "info tuple must have exactly 5 elements",
        });
    }

    match kind.as_str() {
        "send" | "receive" => {
            let serial = parse_seq_serial(&els[1])?;
            let from = parse_seq_endpoint(&els[2])?;
            let to = parse_seq_endpoint(&els[3])?;
            let message = std::mem::replace(&mut els[4], Term::Nil);
            if kind.as_str() == "send" {
                Ok(SeqTraceInfo::Send {
                    serial,
                    from,
                    to,
                    message,
                })
            } else {
                Ok(SeqTraceInfo::Receive {
                    serial,
                    from,
                    to,
                    message,
                })
            }
        }
        "print" => {
            let serial = parse_seq_serial(&els[1])?;
            let from = parse_seq_endpoint(&els[2])?;
            // els[3] is reserved and unused per the documented print shape
            let info = std::mem::replace(&mut els[4], Term::Nil);
            Ok(SeqTraceInfo::Print { serial, from, info })
        }
        _ => Err(TraceError::InvalidTagPayload {
            tag: "seq_trace_info",
            detail: "unknown seq_trace info kind",
        }),
    }
}

fn parse_seq_serial(term: &Term) -> Result<SeqSerial, TraceError> {
    // {PreviousSerial, ThisSerial}
    match term {
        Term::Tuple(els) if els.len() == 2 => {
            let previous = match term_to_u64_strict(&els[0]) {
                Ok(n) => n,
                Err(TermConvertError::NotInteger) => {
                    return Err(TraceError::InvalidTagPayload {
                        tag: "seq_serial",
                        detail: "previous serial is not an integer",
                    });
                }
                Err(TermConvertError::Overflow(desc)) => {
                    return Err(TraceError::IntegerOverflow {
                        context: "seq_serial previous",
                        term: desc,
                    });
                }
            };
            let current = match term_to_u64_strict(&els[1]) {
                Ok(n) => n,
                Err(TermConvertError::NotInteger) => {
                    return Err(TraceError::InvalidTagPayload {
                        tag: "seq_serial",
                        detail: "current serial is not an integer",
                    });
                }
                Err(TermConvertError::Overflow(desc)) => {
                    return Err(TraceError::IntegerOverflow {
                        context: "seq_serial current",
                        term: desc,
                    });
                }
            };
            Ok(SeqSerial { previous, current })
        }
        _ => Err(TraceError::InvalidTagPayload {
            tag: "seq_serial",
            detail: "serial is not a 2-tuple",
        }),
    }
}

fn parse_seq_endpoint(term: &Term) -> Result<SeqEndpoint, TraceError> {
    match term {
        Term::Pid(p) => Ok(SeqEndpoint::Pid(p.clone())),
        Term::Port(p) => Ok(SeqEndpoint::Port(p.clone())),
        // A bare atom in the sequential endpoint grammar is a node name
        // (lib/kernel/src/seq_trace.erl: "a node name represented as an
        // atom"); the distributed emitters forward the distribution
        // sysname here.
        Term::Atom(a) => Ok(SeqEndpoint::Node(a.clone())),
        Term::Tuple(els) if els.len() == 2 => {
            let name = term_to_atom(&els[0]).ok_or(TraceError::InvalidTagPayload {
                tag: "seq_endpoint",
                detail: "name element is not an atom",
            })?;
            let node = parse_node_name_from_atom(&els[1]).ok_or(TraceError::InvalidTagPayload {
                tag: "seq_endpoint",
                detail: "node element is not a valid node name",
            })?;
            Ok(SeqEndpoint::RegisteredOnNode { name, node })
        }
        _ => Err(TraceError::InvalidTagPayload {
            tag: "seq_endpoint",
            detail: "unrecognised endpoint shape",
        }),
    }
}

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

fn term_to_tracee(term: &Term) -> Result<Tracee, TraceError> {
    match term {
        Term::Pid(p) => Ok(Tracee::Pid(p.clone())),
        Term::Port(p) => Ok(Tracee::Port(p.clone())),
        _ => Err(TraceError::InvalidTracee),
    }
}

fn term_to_pid(term: &Term) -> Result<Pid, TraceError> {
    match term {
        Term::Pid(p) => Ok(p.clone()),
        _ => Err(TraceError::InvalidTagPayload {
            tag: "pid",
            detail: "expected a pid term",
        }),
    }
}

fn term_to_atom(term: &Term) -> Option<Atom> {
    match term {
        Term::Atom(a) => Some(a.clone()),
        _ => None,
    }
}

/// Internal error returned by `term_to_u32`.
///
/// Distinguishes "wasn't an integer-bearing term at all" (caller maps
/// to an `InvalidTagPayload` describing the field) from "was an
/// integer but the value does not fit u32" (caller maps to
/// `IntegerOverflow`, carrying the diagnostic term shape). Splitting
/// the two keeps a truncated value from being coerced into the
/// dataflow.
enum TermConvertError {
    NotInteger,
    Overflow(TermDescription),
}

fn term_to_u32(term: &Term) -> Result<u32, TermConvertError> {
    match term {
        // SmallInteger is u8 in erly-etf; always fits u32.
        Term::SmallInteger(n) => Ok(*n as u32),
        // Integer is i32; negative values wrap to large u32 under `as`,
        // so use try_from and surface the typed overflow instead.
        Term::Integer(n) => {
            u32::try_from(*n).map_err(|_| TermConvertError::Overflow(describe_term(term)))
        }
        Term::BigInt(b) => {
            let as_i64 =
                bigint_to_i64(b).ok_or_else(|| TermConvertError::Overflow(describe_term(term)))?;
            u32::try_from(as_i64).map_err(|_| TermConvertError::Overflow(describe_term(term)))
        }
        _ => Err(TermConvertError::NotInteger),
    }
}

/// Lift `term_to_u32` into a `TraceError` using the caller's `tag` and
/// per-field `not_integer_detail` so a non-integer term and an
/// overflowing integer surface as the appropriate typed variant.
fn term_to_u32_with_context(
    term: &Term,
    tag: &'static str,
    not_integer_detail: &'static str,
    overflow_context: &'static str,
) -> Result<u32, TraceError> {
    match term_to_u32(term) {
        Ok(n) => Ok(n),
        Err(TermConvertError::NotInteger) => Err(TraceError::InvalidTagPayload {
            tag,
            detail: not_integer_detail,
        }),
        Err(TermConvertError::Overflow(desc)) => Err(TraceError::IntegerOverflow {
            context: overflow_context,
            term: desc,
        }),
    }
}

/// Like `term_to_u64` but distinguishes a genuine non-integer term from a
/// BigInt that overflows u64 range (including negative BigInts).
fn term_to_u64_strict(term: &Term) -> Result<u64, TermConvertError> {
    match term {
        Term::SmallInteger(n) => Ok(u64::from(*n)),
        Term::Integer(n) => {
            u64::try_from(*n).map_err(|_| TermConvertError::Overflow(describe_term(term)))
        }
        Term::BigInt(_) => {
            // Delegate to erly-etf's term_to_u64; it returns None for negative
            // values and for values with more than 8 magnitude bytes. Both are
            // overflow, not "not an integer".
            erly_etf::term_to_u64(term)
                .ok_or_else(|| TermConvertError::Overflow(describe_term(term)))
        }
        _ => Err(TermConvertError::NotInteger),
    }
}

/// Decode an i64 component of the StrictMonotonic timestamp tuple,
/// distinguishing "not an integer" from "BigInt does not fit i64".
///
/// A BigInt that does not fit i64 surfaces as `IntegerOverflow`, not
/// `InvalidTagPayload`.
fn parse_strict_monotonic_i64(
    term: &Term,
    not_integer_detail: &'static str,
    overflow_context: &'static str,
) -> Result<i64, TraceError> {
    match term {
        Term::SmallInteger(n) => Ok(*n as i64),
        Term::Integer(n) => Ok(*n as i64),
        Term::BigInt(b) => bigint_to_i64(b).ok_or_else(|| TraceError::IntegerOverflow {
            context: overflow_context,
            term: describe_term(term),
        }),
        _ => Err(TraceError::InvalidTagPayload {
            tag: "timestamp",
            detail: not_integer_detail,
        }),
    }
}

/// Decode a `BigInt` as an `i64`, returning `None` when the magnitude
/// exceeds the i64 range.
///
/// Three overflow conditions are caught:
///
/// 1. More than 8 magnitude bytes: any higher-order bytes would be
///    dropped by a `take(8)` and the result silently truncated.
/// 2. Positive value exceeding `i64::MAX`: the low 8 bytes accumulate
///    into a `u64` whose high bit lands in the i64 sign bit, producing
///    a negative `i64` for a value that does not fit.
/// 3. Negative value with magnitude exceeding `i64::MAX`: only
///    `-(2^63)` (`i64::MIN`) is representable; any larger magnitude
///    overflows on negate.
fn bigint_to_i64(b: &erly_etf::BigInt) -> Option<i64> {
    use erly_etf::Sign;

    if b.digits.len() > 8 {
        return None;
    }

    let mut buf = [0u8; 8];
    buf[..b.digits.len()].copy_from_slice(&b.digits);
    let magnitude = u64::from_le_bytes(buf);

    match b.sign {
        Sign::Positive => i64::try_from(magnitude).ok(),
        Sign::Negative => {
            // -(magnitude). Only `-(i64::MAX as u64 + 1) == i64::MIN` and
            // anything smaller in magnitude is representable.
            if magnitude <= i64::MAX as u64 {
                Some(-(magnitude as i64))
            } else if magnitude == (i64::MAX as u64) + 1 {
                Some(i64::MIN)
            } else {
                None
            }
        }
    }
}

/// Semantic integer-zero test across the supported numeric forms.
///
/// Scheduling sentinels (`in`/`out` MFA slot, port running idle) are
/// documented as "integer 0"; an integer zero encoded as a
/// boxed `BigInt` is the same value and must be recognized the same
/// way, independent of its ETF representation.
fn is_integer_zero(term: &Term) -> bool {
    match term {
        Term::SmallInteger(0) | Term::Integer(0) => true,
        Term::BigInt(b) => b.digits.iter().all(|&d| d == 0),
        _ => false,
    }
}

fn parse_mfa_arity_only(term: &Term, tag: &'static str) -> Result<Mfa, TraceError> {
    // {M, F, A} where A is a u32 arity
    match term {
        Term::Tuple(els) if els.len() == 3 => {
            let module = term_to_atom(&els[0]).ok_or(TraceError::InvalidTagPayload {
                tag,
                detail: "MFA module is not an atom",
            })?;
            let function = term_to_atom(&els[1]).ok_or(TraceError::InvalidTagPayload {
                tag,
                detail: "MFA function is not an atom",
            })?;
            let arity =
                term_to_u32_with_context(&els[2], tag, "MFA arity is not an integer", "MFA arity")?;
            Ok(Mfa {
                module,
                function,
                arity,
            })
        }
        _ => Err(TraceError::InvalidTagPayload {
            tag,
            detail: "MFA is not a 3-tuple",
        }),
    }
}

/// Parse `{M, F, Args | Arity}` and return `(Mfa, Option<Vec<Term>>)`.
///
/// `Mfa.arity` is always the arity count. When the third element is a list
/// (args form), `args` is `Some(arg_list)` and `arity` is set to the list
/// length. When the third element is an integer, `args` is `None` and
/// `arity` is that integer. This separates the identity type concern
/// (`Mfa`) from the trace-events concern (whether actual args were captured).
fn parse_mfa_with_args(
    term: &mut Term,
    tag: &'static str,
) -> Result<(Mfa, Option<Vec<Term>>), TraceError> {
    // {M, F, Args} where Args can be a list (call) or an arity integer
    // (spawn/spawned). We accept both.
    match term {
        Term::Tuple(els) if els.len() == 3 => {
            let module = term_to_atom(&els[0]).ok_or(TraceError::InvalidTagPayload {
                tag,
                detail: "MFA module is not an atom",
            })?;
            let function = term_to_atom(&els[1]).ok_or(TraceError::InvalidTagPayload {
                tag,
                detail: "MFA function is not an atom",
            })?;
            let (arity, args) = match &mut els[2] {
                Term::Nil => (0u32, Some(vec![])),
                Term::List { elements, tail } => {
                    if !matches!(tail.as_ref(), Term::Nil) {
                        return Err(TraceError::InvalidTagPayload {
                            tag,
                            detail: "MFA args is an improper list",
                        });
                    }
                    let elems = std::mem::take(elements);
                    // The published arity must equal the retained
                    // argument count: a checked conversion keeps
                    // `Mfa.arity` and `args.len()` in agreement on
                    // platforms where `usize` is wider than `u32`.
                    let len = u32::try_from(elems.len()).map_err(|_| {
                        TraceError::InvalidTagPayload {
                            tag,
                            detail: "MFA arg list length exceeds the u32 arity range",
                        }
                    })?;
                    (len, Some(elems))
                }
                // Integer arity (spawn/spawned emit arity when undef MFA)
                arity_term => {
                    let a = term_to_u32_with_context(
                        arity_term,
                        tag,
                        "MFA third element is not a list or integer",
                        "MFA arity",
                    )?;
                    (a, None)
                }
            };
            Ok((
                Mfa {
                    module,
                    function,
                    arity,
                },
                args,
            ))
        }
        _ => Err(TraceError::InvalidTagPayload {
            tag,
            detail: "MFA is not a 3-tuple",
        }),
    }
}

// For `in`/`out`/`in_exiting`/`out_exiting`/`out_exited` on pids:
// MFA is {M,F,A} arity-only or integer 0.
fn parse_optional_mfa(term: &Term, tag: &'static str) -> Result<Option<Mfa>, TraceError> {
    if is_integer_zero(term) {
        return Ok(None);
    }
    // Try arity-only first.
    match term {
        Term::Tuple(els) if els.len() == 3 => {
            let mfa = parse_mfa_arity_only(term, tag)?;
            Ok(Some(mfa))
        }
        _ => Err(TraceError::InvalidTagPayload {
            tag,
            detail: "expected {M,F,A} tuple or integer 0",
        }),
    }
}

fn parse_port_running_what(term: &Term) -> Result<PortRunningWhat, TraceError> {
    match term {
        Term::Atom(a) => Ok(PortRunningWhat::Callback(a.clone())),
        // Normal port scheduling emits integer 0 (make_small(0)) via
        // trace_sched_ports in erl_trace.c:2300 and erl_port_task.c:1112,1715.
        Term::SmallInteger(0) | Term::Integer(0) => Ok(PortRunningWhat::Idle),
        _ => Err(TraceError::InvalidTagPayload {
            tag: "port_running",
            detail: "expected atom or integer 0 for port running info",
        }),
    }
}

fn parse_send_target(term: &Term) -> Result<SendTarget, TraceError> {
    match term {
        Term::Pid(p) => Ok(SendTarget::Pid(p.clone())),
        Term::Port(p) => Ok(SendTarget::Port(p.clone())),
        Term::Atom(a) => Ok(SendTarget::RegisteredName(a.clone())),
        Term::Reference(r) => Ok(SendTarget::Alias(r.clone())),
        Term::Tuple(els) if els.len() == 2 => {
            let name = term_to_atom(&els[0]).ok_or(TraceError::InvalidTagPayload {
                tag: "send_target",
                detail: "name element is not an atom",
            })?;
            let node = parse_node_name_from_atom(&els[1]).ok_or(TraceError::InvalidTagPayload {
                tag: "send_target",
                detail: "node element is not a valid node name atom",
            })?;
            Ok(SendTarget::RegisteredOnNode { name, node })
        }
        _ => Err(TraceError::InvalidTagPayload {
            tag: "send_target",
            detail: "unrecognised send target shape",
        }),
    }
}

fn parse_node_name_from_atom(term: &Term) -> Option<NodeName> {
    match term {
        Term::Atom(a) => NodeName::parse(a.as_str()).ok(),
        _ => None,
    }
}

fn parse_exception_class_val(
    term: &mut Term,
) -> Result<(ExceptionClass, erly_etf::Term), TraceError> {
    match term {
        Term::Tuple(els) if els.len() == 2 => {
            let class = match &els[0] {
                Term::Atom(a) => match a.as_str() {
                    "error" => ExceptionClass::Error,
                    "exit" => ExceptionClass::Exit,
                    "throw" => ExceptionClass::Throw,
                    _ => ExceptionClass::Other(a.clone()),
                },
                _ => {
                    return Err(TraceError::InvalidTagPayload {
                        tag: "exception_from",
                        detail: "exception class is not an atom",
                    });
                }
            };
            let value = std::mem::replace(&mut els[1], Term::Nil);
            Ok((class, value))
        }
        _ => Err(TraceError::InvalidTagPayload {
            tag: "exception_from",
            detail: "exception class/value is not a 2-tuple",
        }),
    }
}

fn parse_gc_info(term: &mut Term, tag: &'static str) -> Result<GcInfo, TraceError> {
    // GC info is a proplist: [{Key, Value}, ...]. Each recognized
    // integer key assigns its typed slot on every occurrence, so a
    // repeated key's last occurrence wins; repeats are not retained
    // in `extra` (which holds only unrecognized keys and recognized
    // keys with non-integer values). OTP's gc_info emitter writes
    // each key once.
    let items = take_proplist_items(term).ok_or(TraceError::InvalidTagPayload {
        tag,
        detail: "GC info is not a list",
    })?;

    let mut heap_size = None;
    let mut old_heap_size = None;
    let mut stack_size = None;
    let mut recent_size = None;
    let mut mbuf_size = None;
    let mut heap_block_size = None;
    let mut old_heap_block_size = None;
    let mut bin_vheap_size = None;
    let mut bin_vheap_block_size = None;
    let mut bin_old_vheap_size = None;
    let mut bin_old_vheap_block_size = None;
    let mut wordsize = None;
    let mut extra = Vec::new();

    for (key, val) in items {
        match key.as_str() {
            "heap_size" => match term_to_u64_strict(&val) {
                Ok(n) => heap_size = Some(n),
                Err(TermConvertError::NotInteger) => extra.push((key, val)),
                Err(TermConvertError::Overflow(desc)) => {
                    return Err(TraceError::IntegerOverflow {
                        context: "gc_info heap_size",
                        term: desc,
                    });
                }
            },
            "old_heap_size" => match term_to_u64_strict(&val) {
                Ok(n) => old_heap_size = Some(n),
                Err(TermConvertError::NotInteger) => extra.push((key, val)),
                Err(TermConvertError::Overflow(desc)) => {
                    return Err(TraceError::IntegerOverflow {
                        context: "gc_info old_heap_size",
                        term: desc,
                    });
                }
            },
            "stack_size" => match term_to_u64_strict(&val) {
                Ok(n) => stack_size = Some(n),
                Err(TermConvertError::NotInteger) => extra.push((key, val)),
                Err(TermConvertError::Overflow(desc)) => {
                    return Err(TraceError::IntegerOverflow {
                        context: "gc_info stack_size",
                        term: desc,
                    });
                }
            },
            "recent_size" => match term_to_u64_strict(&val) {
                Ok(n) => recent_size = Some(n),
                Err(TermConvertError::NotInteger) => extra.push((key, val)),
                Err(TermConvertError::Overflow(desc)) => {
                    return Err(TraceError::IntegerOverflow {
                        context: "gc_info recent_size",
                        term: desc,
                    });
                }
            },
            "mbuf_size" => match term_to_u64_strict(&val) {
                Ok(n) => mbuf_size = Some(n),
                Err(TermConvertError::NotInteger) => extra.push((key, val)),
                Err(TermConvertError::Overflow(desc)) => {
                    return Err(TraceError::IntegerOverflow {
                        context: "gc_info mbuf_size",
                        term: desc,
                    });
                }
            },
            "heap_block_size" => match term_to_u64_strict(&val) {
                Ok(n) => heap_block_size = Some(n),
                Err(TermConvertError::NotInteger) => extra.push((key, val)),
                Err(TermConvertError::Overflow(desc)) => {
                    return Err(TraceError::IntegerOverflow {
                        context: "gc_info heap_block_size",
                        term: desc,
                    });
                }
            },
            "old_heap_block_size" => match term_to_u64_strict(&val) {
                Ok(n) => old_heap_block_size = Some(n),
                Err(TermConvertError::NotInteger) => extra.push((key, val)),
                Err(TermConvertError::Overflow(desc)) => {
                    return Err(TraceError::IntegerOverflow {
                        context: "gc_info old_heap_block_size",
                        term: desc,
                    });
                }
            },
            "bin_vheap_size" => match term_to_u64_strict(&val) {
                Ok(n) => bin_vheap_size = Some(n),
                Err(TermConvertError::NotInteger) => extra.push((key, val)),
                Err(TermConvertError::Overflow(desc)) => {
                    return Err(TraceError::IntegerOverflow {
                        context: "gc_info bin_vheap_size",
                        term: desc,
                    });
                }
            },
            "bin_vheap_block_size" => match term_to_u64_strict(&val) {
                Ok(n) => bin_vheap_block_size = Some(n),
                Err(TermConvertError::NotInteger) => extra.push((key, val)),
                Err(TermConvertError::Overflow(desc)) => {
                    return Err(TraceError::IntegerOverflow {
                        context: "gc_info bin_vheap_block_size",
                        term: desc,
                    });
                }
            },
            "bin_old_vheap_size" => match term_to_u64_strict(&val) {
                Ok(n) => bin_old_vheap_size = Some(n),
                Err(TermConvertError::NotInteger) => extra.push((key, val)),
                Err(TermConvertError::Overflow(desc)) => {
                    return Err(TraceError::IntegerOverflow {
                        context: "gc_info bin_old_vheap_size",
                        term: desc,
                    });
                }
            },
            "bin_old_vheap_block_size" => match term_to_u64_strict(&val) {
                Ok(n) => bin_old_vheap_block_size = Some(n),
                Err(TermConvertError::NotInteger) => extra.push((key, val)),
                Err(TermConvertError::Overflow(desc)) => {
                    return Err(TraceError::IntegerOverflow {
                        context: "gc_info bin_old_vheap_block_size",
                        term: desc,
                    });
                }
            },
            "wordsize" => {
                // The narrowing question is different from the u64 keys: a
                // present integer that does not fit u32 surfaces as a typed
                // overflow error. A non-integer wordsize goes to extra, the
                // same as unknown keys with wrong types.
                match term_to_u32(&val) {
                    Ok(n) => wordsize = Some(n),
                    Err(TermConvertError::NotInteger) => extra.push((key, val)),
                    Err(TermConvertError::Overflow(desc)) => {
                        return Err(TraceError::IntegerOverflow {
                            context: "gc_info wordsize",
                            term: desc,
                        });
                    }
                }
            }
            _ => {
                extra.push((key, val));
            }
        }
    }

    Ok(GcInfo {
        heap_size,
        old_heap_size,
        stack_size,
        recent_size,
        mbuf_size,
        heap_block_size,
        old_heap_block_size,
        bin_vheap_size,
        bin_vheap_block_size,
        bin_old_vheap_size,
        bin_old_vheap_block_size,
        wordsize,
        extra,
    })
}

/// Extract `(Atom, Term)` pairs from a proplist term. Returns `None` if the
/// term is not a proper list of 2-tuples with atom keys.
fn take_proplist_items(term: &mut Term) -> Option<Vec<(Atom, Term)>> {
    let items = match term {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            std::mem::take(elements)
        }
        _ => return None,
    };
    let mut result = Vec::with_capacity(items.len());
    for mut item in items {
        match &mut item {
            Term::Tuple(pair) if pair.len() == 2 => {
                let key = term_to_atom(&pair[0])?;
                let value = std::mem::replace(&mut pair[1], Term::Nil);
                result.push((key, value));
            }
            _ => return None,
        }
    }
    Some(result)
}
