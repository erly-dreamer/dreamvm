//! Unit tests for frame parsing and event parsing error paths.

use erly_etf::{BigInt, Sign, Term, TermDescription};
use erly_symbols::{Atom, Pid};
use erly_trace::events::{
    PortRunningWhat, ReceiveMessage, SendTarget, TraceError, TraceEvent, TraceEventKind, Tracee,
    frames, parse_event,
};
use std::str::FromStr;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::Atom(Atom::from_str(s).unwrap())
}

fn pid_term() -> Term {
    let node = Atom::from_str("nonode@nohost").unwrap();
    Term::Pid(Pid::new(node, 1, 0, 1))
}

fn tuple(els: Vec<Term>) -> Term {
    Term::Tuple(els)
}

fn proper_list(els: Vec<Term>) -> Term {
    if els.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: els,
            tail: Box::new(Term::Nil),
        }
    }
}

// ---------------------------------------------------------------------------
// TruncatedFrameHeader
// ---------------------------------------------------------------------------

#[test]
fn truncated_frame_header_1_byte() {
    let bytes = [0u8];
    let mut it = frames(&bytes);
    let err = it.next().unwrap().unwrap_err();
    assert!(
        matches!(err, TraceError::TruncatedFrameHeader { remaining: 1 }),
        "got {err:?}"
    );
    assert!(it.next().is_none());
}

#[test]
fn truncated_frame_header_4_bytes() {
    let bytes = [0u8, 0, 0, 0];
    let mut it = frames(&bytes);
    let err = it.next().unwrap().unwrap_err();
    assert!(
        matches!(err, TraceError::TruncatedFrameHeader { remaining: 4 }),
        "got {err:?}"
    );
    assert!(it.next().is_none());
}

// ---------------------------------------------------------------------------
// TruncatedFrameBody
// ---------------------------------------------------------------------------

#[test]
fn truncated_frame_body() {
    // Op=0, Size=10, but only 2 bytes of body.
    let mut bytes = vec![0u8, 0, 0, 0, 10];
    bytes.extend_from_slice(&[0xAB, 0xCD]);
    let mut it = frames(&bytes);
    let err = it.next().unwrap().unwrap_err();
    assert!(
        matches!(
            err,
            TraceError::TruncatedFrameBody {
                declared_size: 10,
                remaining: 2
            }
        ),
        "got {err:?}"
    );
    assert!(it.next().is_none());
}

// ---------------------------------------------------------------------------
// UnknownFrameOp
// ---------------------------------------------------------------------------

#[test]
fn unknown_frame_op() {
    // A valid Drop(7) frame follows the rejected header so the final
    // None can only come from the framer parking at end-of-input on
    // the error, not from the input simply having ended there.
    let mut bytes = vec![42u8, 0, 0, 0, 0];
    bytes.extend_from_slice(&[1, 0, 0, 0, 7]);
    let mut it = frames(&bytes);
    let err = it.next().unwrap().unwrap_err();
    assert!(
        matches!(err, TraceError::UnknownFrameOp { op: 42 }),
        "got {err:?}"
    );
    assert!(it.next().is_none());
}

// ---------------------------------------------------------------------------
// Op==1 (Drop frame)
// ---------------------------------------------------------------------------

#[test]
fn drop_frame_op1() {
    // Op=1, Size=42 -> Frame::Drop { dropped: 42 }
    let bytes = [1u8, 0, 0, 0, 42];
    let mut it = frames(&bytes);
    let frame = it.next().unwrap().unwrap();
    assert!(
        matches!(frame, erly_trace::events::Frame::Drop { dropped: 42 }),
        "got {frame:?}"
    );
    assert!(it.next().is_none());
}

// ---------------------------------------------------------------------------
// Clean end-of-input
// ---------------------------------------------------------------------------

#[test]
fn empty_input_yields_none() {
    let mut it = frames(&[]);
    assert!(it.next().is_none());
}

// ---------------------------------------------------------------------------
// InvalidTracee
// ---------------------------------------------------------------------------

#[test]
fn invalid_tracee_not_pid_or_port() {
    // {trace, some_atom, exit, normal}
    let t = tuple(vec![
        atom("trace"),
        atom("not_a_pid"),
        atom("exit"),
        atom("normal"),
    ]);
    let err = parse_event(t).unwrap_err();
    assert!(matches!(err, TraceError::InvalidTracee), "got {err:?}");
}

// ---------------------------------------------------------------------------
// UnknownTraceShape
// ---------------------------------------------------------------------------

#[test]
fn unknown_trace_shape_non_tuple() {
    let t = atom("hello");
    let err = parse_event(t).unwrap_err();
    assert_eq!(
        err,
        TraceError::UnknownTraceShape {
            term: TermDescription::Atom("hello".to_owned()),
        }
    );
}

#[test]
fn unknown_trace_shape_empty_tuple() {
    let t = tuple(vec![]);
    let err = parse_event(t).unwrap_err();
    assert_eq!(
        err,
        TraceError::UnknownTraceShape {
            term: TermDescription::Tuple(0),
        }
    );
}

#[test]
fn unknown_trace_shape_unknown_tag() {
    let t = tuple(vec![atom("foobar"), atom("x")]);
    let err = parse_event(t).unwrap_err();
    assert_eq!(
        err,
        TraceError::UnknownTraceShape {
            term: TermDescription::Tuple(2),
        }
    );
}

#[test]
fn unknown_trace_shape_display_carries_term_shape() {
    // The retained shape description must surface in the Display form
    // too, so a printed error says what was rejected, not just that
    // something was.
    let err = parse_event(atom("hello")).unwrap_err();
    assert_eq!(
        err.to_string(),
        "term did not match any known trace-message shape (term shape: atom `hello`)"
    );
    let err = parse_event(tuple(vec![atom("a"), atom("b")])).unwrap_err();
    assert!(err.to_string().contains("term shape: tuple/2"), "got {err}");
}

// ---------------------------------------------------------------------------
// UnknownTraceTag: {trace, Pid, future_tag, ...} -- outer shape is `trace`
// but the inner tag is not in the known set.
// ---------------------------------------------------------------------------

#[test]
fn unknown_trace_tag_in_trace_tuple() {
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("some_future_tag"),
        atom("payload"),
    ]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(err, TraceError::UnknownTraceTag { ref tag } if tag == "some_future_tag"),
        "got {err:?}"
    );
}

#[test]
fn trace_ts_without_payload_and_timestamp_reports_short_tuple() {
    for final_term in [atom("normal"), Term::SmallInteger(7)] {
        let t = tuple(vec![atom("trace_ts"), pid_term(), atom("exit"), final_term]);

        let error = parse_event(t).unwrap_err();

        assert!(matches!(
            error,
            TraceError::InvalidTagPayload {
                tag: "trace_ts",
                detail: "tuple too short",
            }
        ));
    }
}

// ---------------------------------------------------------------------------
// InvalidTagPayload: call with malformed MFA
// ---------------------------------------------------------------------------

#[test]
fn invalid_tag_payload_call_bad_mfa() {
    // {trace, Pid, call, not_a_tuple}
    let t = tuple(vec![atom("trace"), pid_term(), atom("call"), atom("oops")]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(err, TraceError::InvalidTagPayload { tag: "call", .. }),
        "got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// InvalidTagPayload: gc_minor_start with GC info that is not a proplist
// ---------------------------------------------------------------------------

#[test]
fn invalid_tag_payload_gc_info_not_a_proplist() {
    // {trace, Pid, gc_minor_start, Info} with Info a non-list, and with
    // Info a proper list whose pair has a non-atom key.
    for info in [
        atom("bad"),
        list(vec![tuple(vec![
            Term::SmallInteger(1),
            Term::SmallInteger(2),
        ])]),
    ] {
        let t = tuple(vec![
            atom("trace"),
            pid_term(),
            atom("gc_minor_start"),
            info,
        ]);
        let err = parse_event(t).unwrap_err();
        assert_eq!(
            err,
            TraceError::InvalidTagPayload {
                tag: "gc_minor_start",
                detail: "GC info is not a proper list of {atom, value} pairs",
            }
        );
    }
}

// ---------------------------------------------------------------------------
// Happy-path: send
// ---------------------------------------------------------------------------

#[test]
fn happy_send() {
    // {trace, Pid, send, hello, Pid}
    // The target differs from the tracee (1,0,1) so a parser that
    // copies the tracee slot into the target fails here.
    let target = Pid::new(Atom::from_str("nonode@nohost").unwrap(), 2, 0, 1);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("send"),
        atom("hello"),
        Term::Pid(target.clone()),
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::Send {
                message,
                to,
                pam_result,
            } => {
                assert_eq!(*message, atom("hello"), "message payload");
                assert_eq!(*to, SendTarget::Pid(target), "send target");
                assert_eq!(*pam_result, None, "no PAM on the 5-element form");
            }
            other => panic!("expected Send, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

#[test]
fn send_moves_owned_binary_payload_into_event() {
    let payload = vec![0x5a; 4096];
    let original_ptr = payload.as_ptr();
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("send"),
        Term::Binary(payload),
        Term::Pid(Pid::new(Atom::from_str("nonode@nohost").unwrap(), 2, 0, 1)),
    ]);

    let ev = parse_event(t).unwrap();
    let TraceEvent::Trace(message) = ev else {
        panic!("expected trace event");
    };
    let TraceEventKind::Send {
        message: Term::Binary(payload),
        ..
    } = &message.event
    else {
        panic!("expected send with binary payload");
    };

    assert_eq!(
        payload.as_ptr(),
        original_ptr,
        "owned binary allocation should move into the parsed event"
    );
}

// ---------------------------------------------------------------------------
// Receive: ReceiveMessage variants
// ---------------------------------------------------------------------------

// 1. 4-element, non-timeout msg -> Arrived (mailbox arrival).
#[test]
fn receive_4el_non_timeout_is_consumed() {
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("receive"),
        atom("real_msg"),
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::Receive {
                message: ReceiveMessage::Arrived(inner),
                ..
            } => {
                assert_eq!(
                    *inner,
                    Term::Atom(erly_symbols::Atom::from_str("real_msg").unwrap())
                );
            }
            other => panic!("expected Arrived, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// 2. 4-element, msg == atom("timeout") -> UndiscriminatedTimeoutAtom.
#[test]
fn receive_4el_timeout_atom_is_undiscriminated() {
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("receive"),
        atom("timeout"),
    ]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(
            ev,
            TraceEvent::Trace(ref m)
                if matches!(m.event, TraceEventKind::Receive {
                    message: ReceiveMessage::UndiscriminatedTimeoutAtom,
                    ..
                })
        ),
        "expected UndiscriminatedTimeoutAtom, got {ev:?}"
    );
}

// 3. 5-element, msg = real_msg, PAM Node = nonode@nohost -> Arrived.
// Node is a real node name, not clock_service.
#[test]
fn receive_5el_real_node_pam_is_consumed() {
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("receive"),
        atom("real_msg"),
        atom("nonode@nohost"), // PAM Node: real node name
    ]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(
            ev,
            TraceEvent::Trace(ref m)
                if matches!(
                    m.event,
                    TraceEventKind::Receive {
                        message: ReceiveMessage::Arrived(_),
                        ..
                    }
                )
        ),
        "expected Arrived, got {ev:?}"
    );
}

// 4. 5-element, msg = atom("timeout"), PAM = atom("clock_service") -> TimeoutBranch.
// The parser classifies this wire shape (Msg == timeout AND PAM ==
// clock_service) as the after-N timeout branch. The PAM element is
// whatever the capture match spec emitted, so this is a wire-shape
// rule, not sender proof.
#[test]
fn receive_5el_clock_service_and_timeout_is_timeout_branch() {
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("receive"),
        atom("timeout"),
        atom("clock_service"), // PAM Node: ERTS-internal clock_service origin
    ]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(
            ev,
            TraceEvent::Trace(ref m)
                if matches!(m.event, TraceEventKind::Receive {
                    message: ReceiveMessage::TimeoutBranch,
                    ..
                })
        ),
        "expected TimeoutBranch, got {ev:?}"
    );
}

// 5. 5-element, msg = atom("timeout"), PAM Node = real node -> Arrived(timeout).
// Real `Pid ! timeout` send; Node is not clock_service so condition fails.
#[test]
fn receive_5el_real_node_pam_timeout_msg_is_consumed() {
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("receive"),
        atom("timeout"),
        atom("nonode@nohost"), // PAM Node: real node name, not clock_service
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::Receive {
                message: ReceiveMessage::Arrived(inner),
                ..
            } => {
                assert_eq!(
                    *inner,
                    Term::Atom(erly_symbols::Atom::from_str("timeout").unwrap())
                );
            }
            other => panic!("expected Arrived(timeout), got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Happy-path: call with args list
// ---------------------------------------------------------------------------

#[test]
fn happy_call_with_args() {
    let mfa = tuple(vec![
        atom("lists"),
        atom("seq"),
        proper_list(vec![Term::SmallInteger(1), Term::SmallInteger(5)]),
    ]);
    let t = tuple(vec![atom("trace"), pid_term(), atom("call"), mfa]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::Call { mfa, args, extra } => {
                assert_eq!(mfa.module.as_str(), "lists");
                assert_eq!(mfa.function.as_str(), "seq");
                assert_eq!(mfa.arity, 2, "arity equals the captured arg count");
                assert_eq!(
                    args.as_deref(),
                    Some(&[Term::SmallInteger(1), Term::SmallInteger(5)][..]),
                    "the supplied argument list must be retained"
                );
                assert_eq!(*extra, None, "no match-spec extra on the plain form");
            }
            other => panic!("expected Call, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Happy-path: return_from
// ---------------------------------------------------------------------------

#[test]
fn happy_return_from() {
    let mfa = tuple(vec![atom("lists"), atom("seq"), Term::SmallInteger(2)]);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("return_from"),
        mfa,
        proper_list(vec![Term::SmallInteger(1), Term::SmallInteger(2)]),
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::ReturnFrom { mfa, return_value } => {
                assert_eq!(mfa.module.as_str(), "lists");
                assert_eq!(mfa.function.as_str(), "seq");
                assert_eq!(mfa.arity, 2);
                assert_eq!(
                    *return_value,
                    proper_list(vec![Term::SmallInteger(1), Term::SmallInteger(2)]),
                    "the supplied return value must be retained"
                );
            }
            other => panic!("expected ReturnFrom, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Happy-path: spawn
// ---------------------------------------------------------------------------

#[test]
fn happy_spawn() {
    // The child differs from the tracee (1,0,1) so a parser that
    // copies the tracee slot into the spawned pid fails here.
    let child = Pid::new(Atom::from_str("nonode@nohost").unwrap(), 2, 0, 1);
    let mfa = tuple(vec![atom("foo"), atom("bar"), proper_list(vec![])]);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("spawn"),
        Term::Pid(child.clone()),
        mfa,
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::Spawn {
                child: spawned,
                mfa,
                args,
            } => {
                assert_eq!(*spawned, child, "the spawned pid must be retained");
                assert_eq!(mfa.module.as_str(), "foo");
                assert_eq!(mfa.function.as_str(), "bar");
                assert_eq!(mfa.arity, 0);
                assert_eq!(args.as_deref(), Some(&[][..]), "empty args list retained");
            }
            other => panic!("expected Spawn, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Happy-path: exit
// ---------------------------------------------------------------------------

#[test]
fn happy_exit() {
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("exit"),
        atom("normal"),
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::Exit { reason } => {
                assert_eq!(*reason, atom("normal"), "exit reason must be retained");
            }
            other => panic!("expected Exit, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Happy-path: gc_minor_start with proper proplist
// ---------------------------------------------------------------------------

#[test]
fn happy_gc_minor_start() {
    let proplist = proper_list(vec![
        tuple(vec![atom("heap_size"), Term::SmallInteger(100)]),
        tuple(vec![atom("old_heap_size"), Term::SmallInteger(0)]),
        tuple(vec![atom("stack_size"), Term::SmallInteger(10)]),
        tuple(vec![atom("recent_size"), Term::SmallInteger(50)]),
        tuple(vec![atom("mbuf_size"), Term::SmallInteger(0)]),
    ]);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("gc_minor_start"),
        proplist,
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::GcMinorStart { info } => {
                assert_eq!(info.heap_size, Some(100));
                assert_eq!(info.old_heap_size, Some(0));
                assert_eq!(info.stack_size, Some(10));
                assert_eq!(info.recent_size, Some(50));
                assert_eq!(info.mbuf_size, Some(0));
                assert!(
                    info.extra.is_empty(),
                    "every supplied key is typed, extra must be empty: {:?}",
                    info.extra
                );
            }
            other => panic!("expected GcMinorStart, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Repeated gc proplist keys: last occurrence wins, repeats not in extra
// ---------------------------------------------------------------------------

#[test]
fn gc_repeated_key_last_occurrence_wins() {
    // OTP's gc_info emitter writes each key once; if a repeated key
    // appears anyway, the typed field records the last valid numeric
    // occurrence, and a repeated key with a non-integer value still
    // lands in `extra` (documented on `GcInfo`).
    let proplist = proper_list(vec![
        tuple(vec![atom("heap_size"), Term::Integer(100)]),
        tuple(vec![atom("heap_size"), Term::Integer(300)]),
        tuple(vec![atom("heap_size"), atom("not_an_integer")]),
    ]);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("gc_minor_start"),
        proplist,
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::GcMinorStart { info } => {
                assert_eq!(info.heap_size, Some(300));
                // The nonnumeric repeat is preserved in `extra` next
                // to unknown keys.
                assert_eq!(info.extra.len(), 1, "nonnumeric repeat stays in extra");
                assert_eq!(info.extra[0].0.as_str(), "heap_size");
            }
            other => panic!("expected GcMinorStart, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Timestamp: trace_ts with now-style timestamp
// ---------------------------------------------------------------------------

#[test]
fn timestamp_now_style() {
    let ts = tuple(vec![
        Term::SmallInteger(1),
        Term::SmallInteger(2),
        Term::SmallInteger(3),
    ]);
    let t = tuple(vec![
        atom("trace_ts"),
        pid_term(),
        atom("exit"),
        atom("normal"),
        ts,
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => {
            assert!(
                matches!(
                    m.timestamp,
                    Some(erly_trace::events::Timestamp::NowStyle {
                        mega_seconds: 1,
                        seconds: 2,
                        micro_seconds: 3
                    })
                ),
                "unexpected timestamp: {:?}",
                m.timestamp
            );
        }
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Timestamp: monotonic
// ---------------------------------------------------------------------------

#[test]
fn timestamp_monotonic() {
    let t = tuple(vec![
        atom("trace_ts"),
        pid_term(),
        atom("exit"),
        atom("normal"),
        Term::Integer(12345),
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => {
            assert!(
                matches!(
                    m.timestamp,
                    Some(erly_trace::events::Timestamp::Monotonic(12345))
                ),
                "unexpected timestamp: {:?}",
                m.timestamp
            );
        }
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Timestamp: strict monotonic
// ---------------------------------------------------------------------------

#[test]
fn timestamp_strict_monotonic() {
    let ts = tuple(vec![Term::Integer(1000), Term::Integer(42)]);
    let t = tuple(vec![
        atom("trace_ts"),
        pid_term(),
        atom("exit"),
        atom("normal"),
        ts,
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => {
            assert!(
                matches!(
                    m.timestamp,
                    Some(erly_trace::events::Timestamp::StrictMonotonic {
                        monotonic: 1000,
                        unique: 42
                    })
                ),
                "unexpected timestamp: {:?}",
                m.timestamp
            );
        }
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// in-band {drop, N} term surfaces as TraceEvent::Drop
// ---------------------------------------------------------------------------

#[test]
fn inband_drop_term() {
    let t = tuple(vec![atom("drop"), Term::SmallInteger(7)]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(ev, TraceEvent::Drop(7)),
        "expected Drop(7), got {ev:?}"
    );
}

// ---------------------------------------------------------------------------
// link / unlink dispatch by tracee type (pid vs port)
// ---------------------------------------------------------------------------

#[test]
fn link_with_pid_tracee() {
    // The linked pid differs from the tracee (1,0,1) so a parser that
    // copies the tracee slot into the link target fails here.
    let linked = Pid::new(Atom::from_str("nonode@nohost").unwrap(), 2, 0, 1);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("link"),
        Term::Pid(linked.clone()),
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::Link { to } => {
                assert_eq!(*to, linked, "the linked pid must be retained");
            }
            other => panic!("expected Link, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// return_to with atom `undefined` (unresolvable return PC)
//
// OTP emits atom `undefined` when erts_find_function_from_pc returns NULL
// (BIF returns, fun exits, NIF returns). See erl_trace.c:1046.
// ---------------------------------------------------------------------------

#[test]
fn return_to_undefined_sentinel_yields_none_mfa() {
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("return_to"),
        atom("undefined"),
    ]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(
            ev,
            TraceEvent::Trace(ref m) if matches!(m.event, TraceEventKind::ReturnTo { mfa: None })
        ),
        "expected ReturnTo {{ mfa: None }}, got {ev:?}"
    );
}

#[test]
fn return_to_integer_zero_is_invalid() {
    // OTP never emits integer 0 for return_to (that sentinel belongs to the
    // running_procs in/out tags). Integer 0 is not a valid return_to payload.
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("return_to"),
        Term::SmallInteger(0),
    ]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(
            err,
            TraceError::InvalidTagPayload {
                tag: "return_to",
                ..
            }
        ),
        "expected InvalidTagPayload for integer 0 on return_to, got {err:?}"
    );
}

#[test]
fn return_to_resolved_mfa_yields_some() {
    // {trace, Pid, return_to, {lists, seq, 2}} -- resolved return PC.
    let mfa = tuple(vec![atom("lists"), atom("seq"), Term::SmallInteger(2)]);
    let t = tuple(vec![atom("trace"), pid_term(), atom("return_to"), mfa]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(
            ev,
            TraceEvent::Trace(ref m) if matches!(
                m.event,
                TraceEventKind::ReturnTo { mfa: Some(_) }
            )
        ),
        "expected ReturnTo {{ mfa: Some(_) }}, got {ev:?}"
    );
}

// ---------------------------------------------------------------------------
// exception_from
// ---------------------------------------------------------------------------

#[test]
fn happy_exception_from() {
    let mfa = tuple(vec![atom("foo"), atom("bar"), Term::SmallInteger(1)]);
    let class_val = tuple(vec![atom("error"), atom("badarg")]);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("exception_from"),
        mfa,
        class_val,
    ]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(
            ev,
            TraceEvent::Trace(ref m) if matches!(
                m.event,
                TraceEventKind::ExceptionFrom { class: erly_trace::events::ExceptionClass::Error, .. }
            )
        ),
        "got {ev:?}"
    );
}

// ---------------------------------------------------------------------------
// Timestamp::delta_to
// ---------------------------------------------------------------------------

use erly_trace::events::Timestamp;

#[test]
fn delta_to_now_style_positive() {
    let a = Timestamp::NowStyle {
        mega_seconds: 0,
        seconds: 1,
        micro_seconds: 0,
    };
    let b = Timestamp::NowStyle {
        mega_seconds: 0,
        seconds: 1,
        micro_seconds: 500,
    };
    assert_eq!(a.delta_to(&b), Some(500));
}

#[test]
fn delta_to_now_style_negative() {
    let a = Timestamp::NowStyle {
        mega_seconds: 0,
        seconds: 1,
        micro_seconds: 500,
    };
    let b = Timestamp::NowStyle {
        mega_seconds: 0,
        seconds: 1,
        micro_seconds: 0,
    };
    assert_eq!(a.delta_to(&b), Some(-500));
}

#[test]
fn delta_to_now_style_zero() {
    let a = Timestamp::NowStyle {
        mega_seconds: 1,
        seconds: 2,
        micro_seconds: 3,
    };
    assert_eq!(a.delta_to(&a), Some(0));
}

#[test]
fn delta_to_now_style_large_micro_seconds_crossing_second() {
    // a = 0 mega, 1 sec, 999_999 us  -- just under the second boundary
    // b = 0 mega, 2 sec, 0 us        -- just over; delta should be 1 us
    let a = Timestamp::NowStyle {
        mega_seconds: 0,
        seconds: 1,
        micro_seconds: 999_999,
    };
    let b = Timestamp::NowStyle {
        mega_seconds: 0,
        seconds: 2,
        micro_seconds: 0,
    };
    assert_eq!(a.delta_to(&b), Some(1));
}

#[test]
fn delta_to_now_style_mega_seconds_boundary() {
    // 1 mega-second = 1_000_000 seconds = 1_000_000_000_000 us
    let a = Timestamp::NowStyle {
        mega_seconds: 0,
        seconds: 0,
        micro_seconds: 0,
    };
    let b = Timestamp::NowStyle {
        mega_seconds: 1,
        seconds: 0,
        micro_seconds: 0,
    };
    assert_eq!(a.delta_to(&b), Some(1_000_000_000_000_i64));
}

#[test]
fn delta_to_now_style_max_mega_seconds_does_not_overflow() {
    // The parser accepts full u32 components for NowStyle (parse_timestamp
    // decodes all three tuple elements through term_to_u32_with_context).
    // u32::MAX mega-seconds scales to ~4.29e21 microseconds, which exceeds
    // i64::MAX. The delta arithmetic must not overflow (panic in debug,
    // wrap in release) for any accepted u32 input; widen the intermediate.
    let a = Timestamp::NowStyle {
        mega_seconds: u32::MAX,
        seconds: 0,
        micro_seconds: 0,
    };
    // A neighbour one microsecond later, sharing the same huge mega-seconds.
    let b = Timestamp::NowStyle {
        mega_seconds: u32::MAX,
        seconds: 0,
        micro_seconds: 1,
    };
    // The delta itself is tiny (1 us) and fits i64 comfortably even though
    // the absolute values do not. Without a widened intermediate this
    // panics in debug builds and wraps in release builds.
    assert_eq!(a.delta_to(&b), Some(1));
    assert_eq!(b.delta_to(&a), Some(-1));
    assert_eq!(a.delta_to(&a), Some(0));

    // A pair whose delta exceeds the i64 range exercises the saturating
    // conversion: max-mega + max-seconds + max-micros against zero is
    // ~4.295e21 us, far past i64::MAX (~9.22e18 us).
    let zero = Timestamp::NowStyle {
        mega_seconds: 0,
        seconds: 0,
        micro_seconds: 0,
    };
    let max = Timestamp::NowStyle {
        mega_seconds: u32::MAX,
        seconds: u32::MAX,
        micro_seconds: u32::MAX,
    };
    assert_eq!(zero.delta_to(&max), Some(i64::MAX));
    assert_eq!(max.delta_to(&zero), Some(i64::MIN));
}

#[test]
fn delta_to_monotonic_positive() {
    let a = Timestamp::Monotonic(1000);
    let b = Timestamp::Monotonic(2500);
    assert_eq!(a.delta_to(&b), Some(1500));
}

#[test]
fn delta_to_monotonic_negative() {
    let a = Timestamp::Monotonic(2500);
    let b = Timestamp::Monotonic(1000);
    assert_eq!(a.delta_to(&b), Some(-1500));
}

#[test]
fn delta_to_monotonic_zero() {
    let a = Timestamp::Monotonic(42);
    assert_eq!(a.delta_to(&a), Some(0));
}

#[test]
fn delta_to_monotonic_saturates_at_i64_bounds() {
    let min = Timestamp::Monotonic(i64::MIN);
    let max = Timestamp::Monotonic(i64::MAX);

    assert_eq!(min.delta_to(&max), Some(i64::MAX));
    assert_eq!(max.delta_to(&min), Some(i64::MIN));
}

#[test]
fn delta_to_strict_monotonic_uses_monotonic_field() {
    let a = Timestamp::StrictMonotonic {
        monotonic: 100,
        unique: 1,
    };
    let b = Timestamp::StrictMonotonic {
        monotonic: 200,
        unique: 99,
    };
    // unique suffix is irrelevant to the time delta
    assert_eq!(a.delta_to(&b), Some(100));
}

#[test]
fn delta_to_strict_monotonic_negative() {
    let a = Timestamp::StrictMonotonic {
        monotonic: 500,
        unique: 10,
    };
    let b = Timestamp::StrictMonotonic {
        monotonic: 300,
        unique: 20,
    };
    assert_eq!(a.delta_to(&b), Some(-200));
}

#[test]
fn delta_to_strict_monotonic_saturates_at_i64_bounds() {
    let min = Timestamp::StrictMonotonic {
        monotonic: i64::MIN,
        unique: 1,
    };
    let max = Timestamp::StrictMonotonic {
        monotonic: i64::MAX,
        unique: 2,
    };

    assert_eq!(min.delta_to(&max), Some(i64::MAX));
    assert_eq!(max.delta_to(&min), Some(i64::MIN));
}

#[test]
fn delta_to_cross_variant_returns_none() {
    let now = Timestamp::NowStyle {
        mega_seconds: 0,
        seconds: 0,
        micro_seconds: 0,
    };
    let mono = Timestamp::Monotonic(0);
    let strict = Timestamp::StrictMonotonic {
        monotonic: 0,
        unique: 0,
    };

    assert_eq!(now.delta_to(&mono), None);
    assert_eq!(now.delta_to(&strict), None);
    assert_eq!(mono.delta_to(&now), None);
    assert_eq!(mono.delta_to(&strict), None);
    assert_eq!(strict.delta_to(&now), None);
    assert_eq!(strict.delta_to(&mono), None);
}

// ---------------------------------------------------------------------------
// Timestamp::Ord (same-variant ordering)
// ---------------------------------------------------------------------------

#[test]
fn timestamp_ord_now_style() {
    let earlier = Timestamp::NowStyle {
        mega_seconds: 0,
        seconds: 1,
        micro_seconds: 0,
    };
    let later = Timestamp::NowStyle {
        mega_seconds: 0,
        seconds: 1,
        micro_seconds: 500,
    };
    assert!(earlier < later);
    assert!(later > earlier);
}

#[test]
fn timestamp_ord_monotonic() {
    assert!(Timestamp::Monotonic(10) < Timestamp::Monotonic(20));
    assert!(Timestamp::Monotonic(20) > Timestamp::Monotonic(10));
}

#[test]
fn timestamp_ord_strict_monotonic() {
    let a = Timestamp::StrictMonotonic {
        monotonic: 100,
        unique: 1,
    };
    let b = Timestamp::StrictMonotonic {
        monotonic: 200,
        unique: 1,
    };
    assert!(a < b);
    // The derived field ordering also breaks a monotonic tie on the
    // unique component.
    let tie_lo = Timestamp::StrictMonotonic {
        monotonic: 200,
        unique: 1,
    };
    let tie_hi = Timestamp::StrictMonotonic {
        monotonic: 200,
        unique: 2,
    };
    assert!(tie_lo < tie_hi);
    assert!(b == tie_lo);
}

// ---------------------------------------------------------------------------
// BigInt in timestamp
// ---------------------------------------------------------------------------

#[test]
fn timestamp_bigint_monotonic() {
    // BigInt encoding of value 256 (2-byte little-endian: [0x00, 0x01])
    let big = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0x00, 0x01],
    });
    let t = tuple(vec![
        atom("trace_ts"),
        pid_term(),
        atom("exit"),
        atom("normal"),
        big,
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => {
            assert!(
                matches!(
                    m.timestamp,
                    Some(erly_trace::events::Timestamp::Monotonic(256))
                ),
                "unexpected timestamp: {:?}",
                m.timestamp
            );
        }
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// BigInt overflow -- format-boundary resilience
// ---------------------------------------------------------------------------

#[test]
fn bigint_overflow_more_than_8_digits_in_timestamp() {
    // Nine magnitude bytes. Previously the high byte was silently dropped
    // by `take(8)`, producing a wrong-but-plausible Monotonic value.
    let big = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01],
    });
    let t = tuple(vec![
        atom("trace_ts"),
        pid_term(),
        atom("exit"),
        atom("normal"),
        big,
    ]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(
            err,
            TraceError::IntegerOverflow {
                context: "timestamp monotonic component",
                ..
            }
        ),
        "expected IntegerOverflow, got {err:?}"
    );
}

#[test]
fn bigint_overflow_positive_2_pow_63_in_timestamp() {
    // 2^63: low 8 bytes are [0,0,0,0,0,0,0,0x80]. Previously the high bit
    // landed in the i64 sign position and the result became i64::MIN
    // instead of overflowing.
    let big = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80],
    });
    let t = tuple(vec![
        atom("trace_ts"),
        pid_term(),
        atom("exit"),
        atom("normal"),
        big,
    ]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(err, TraceError::IntegerOverflow { .. }),
        "expected IntegerOverflow, got {err:?}"
    );
}

#[test]
fn bigint_negative_i64_min_in_timestamp_is_accepted() {
    // -(2^63) is exactly i64::MIN; the only representable negative whose
    // magnitude lands on the sign bit. Must decode cleanly, not overflow.
    let big = Term::BigInt(BigInt {
        sign: Sign::Negative,
        digits: vec![0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80],
    });
    let t = tuple(vec![
        atom("trace_ts"),
        pid_term(),
        atom("exit"),
        atom("normal"),
        big,
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => {
            assert!(
                matches!(
                    m.timestamp,
                    Some(erly_trace::events::Timestamp::Monotonic(i64::MIN))
                ),
                "unexpected timestamp: {:?}",
                m.timestamp
            );
        }
        other => panic!("expected Trace, got {other:?}"),
    }
}

#[test]
fn bigint_negative_overflow_below_i64_min_in_timestamp() {
    // Magnitude 2^63 + 1: not representable as i64. Previously `-val`
    // would overflow on `i64::MIN.checked_neg()`-equivalent; current
    // implementation surfaces a typed IntegerOverflow.
    let big = Term::BigInt(BigInt {
        sign: Sign::Negative,
        digits: vec![0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80],
    });
    let t = tuple(vec![
        atom("trace_ts"),
        pid_term(),
        atom("exit"),
        atom("normal"),
        big,
    ]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(err, TraceError::IntegerOverflow { .. }),
        "expected IntegerOverflow, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Helper-fn narrowing -- format-boundary resilience
// ---------------------------------------------------------------------------

#[test]
fn bigint_fits_i64_but_exceeds_u32_in_mfa_arity() {
    // Arity is a u32 in our model. A BigInt whose value fits i64 but
    // exceeds u32::MAX used to flow through `bigint_to_i64(b).map(|n|
    // n as u32)` and silently drop the high 32 bits. Surface the
    // overflow as `IntegerOverflow` so consumers see "this didn't fit"
    // rather than a wrapped value pretending to be the answer.
    //
    // 2^33 == 0x2_0000_0000: low 8 bytes are [0,0,0,0,2,0,0,0]. Fits
    // i64 cleanly; does not fit u32.
    let big = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00],
    });
    let mfa = tuple(vec![atom("mod"), atom("fun"), big]);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("return_from"),
        mfa,
        atom("ok"),
    ]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(
            err,
            TraceError::IntegerOverflow {
                context: "MFA arity",
                ..
            }
        ),
        "expected IntegerOverflow{{context: \"MFA arity\"}}, got {err:?}"
    );
}

#[test]
fn negative_integer_for_u32_field_in_mfa_arity() {
    // `Term::Integer(i32)` carries a signed i32; a negative value
    // for a u32 field used to wrap to a large u32 under `as`.
    // Surface as `IntegerOverflow` instead.
    let mfa = tuple(vec![atom("mod"), atom("fun"), Term::Integer(-1)]);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("return_from"),
        mfa,
        atom("ok"),
    ]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(
            err,
            TraceError::IntegerOverflow {
                context: "MFA arity",
                ..
            }
        ),
        "expected IntegerOverflow{{context: \"MFA arity\"}}, got {err:?}"
    );
}

#[test]
fn strict_monotonic_bigint_overflow_preserves_overflow_specificity() {
    // The StrictMonotonic 2-tuple {Monotonic, Unique} previously
    // routed BigInt overflow through `term_to_i64`, whose `Option`
    // return collapsed both "not an integer" and "BigInt did not
    // fit i64" onto the same `InvalidTagPayload { detail: "monotonic
    // component not an integer" }`. Inline the BigInt arm so the
    // overflow case keeps its `IntegerOverflow` specificity.
    //
    // 2^63: positive, low 8 bytes are [0,0,0,0,0,0,0,0x80]. Does not
    // fit i64.
    let big = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80],
    });
    let ts = tuple(vec![big, Term::SmallInteger(7)]);
    let t = tuple(vec![
        atom("trace_ts"),
        pid_term(),
        atom("exit"),
        atom("normal"),
        ts,
    ]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(
            err,
            TraceError::IntegerOverflow {
                context: "timestamp StrictMonotonic monotonic component",
                ..
            }
        ),
        "expected IntegerOverflow at StrictMonotonic monotonic, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// register / unregister
// ---------------------------------------------------------------------------

#[test]
fn happy_register() {
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("register"),
        atom("my_server"),
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::Register { name } => {
                assert_eq!(name.as_str(), "my_server", "registered name");
            }
            other => panic!("expected Register, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// ProcIn scheduling sentinel: integer 0 carries no MFA
// ---------------------------------------------------------------------------

#[test]
fn proc_in_zero_sentinel_is_none_mfa() {
    // The process scheduling sentinel is the integer value 0 on the
    // wire; it decodes to ProcIn { mfa: None }.
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("in"),
        Term::SmallInteger(0),
    ]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(
            ev,
            TraceEvent::Trace(ref m) if matches!(m.event, TraceEventKind::ProcIn { mfa: None })
        ),
        "expected ProcIn {{ mfa: None }}, got {ev:?}"
    );
}

#[test]
fn proc_in_accepts_boxed_bigint_zero_sentinel() {
    // The scheduling sentinel is the integer value 0, independent of
    // its ETF representation: a boxed BigInt zero must lift to
    // `mfa: None` exactly like the small-integer zero the ordinary
    // producer emits.
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("in"),
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0],
        }),
    ]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(
            ev,
            TraceEvent::Trace(ref m) if matches!(m.event, TraceEventKind::ProcIn { mfa: None })
        ),
        "expected ProcIn {{ mfa: None }} for BigInt zero, got {ev:?}"
    );
}

#[test]
fn port_in_accepts_boxed_bigint_zero_sentinel() {
    // Port scheduling's idle sentinel is likewise the integer value 0
    // regardless of its ETF representation (parse_port_running_what).
    let port_term = {
        let node = Atom::from_str("nonode@nohost").unwrap();
        Term::Port(erly_symbols::Port::new(node, 1, 1))
    };

    let t = tuple(vec![
        atom("trace"),
        port_term,
        atom("in"),
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0],
        }),
    ]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(
            ev,
            TraceEvent::Trace(ref m)
                if matches!(m.event, TraceEventKind::PortIn { what: PortRunningWhat::Idle })
        ),
        "expected PortIn {{ what: Idle }} for BigInt zero, got {ev:?}"
    );
}

// ---------------------------------------------------------------------------
// Tracee type
// ---------------------------------------------------------------------------

#[test]
fn pid_tracee_is_pid_variant() {
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("exit"),
        atom("normal"),
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => {
            assert!(matches!(m.tracee, Tracee::Pid(_)));
        }
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// TraceError::Etf: Op=0 frame with an invalid ETF body
// ---------------------------------------------------------------------------

#[test]
fn etf_decode_error_on_invalid_body() {
    // Op=0 header, Size=2, body is [0xAA, 0xBB] -- not valid ETF.
    let bytes: &[u8] = &[0x00, 0x00, 0x00, 0x00, 0x02, 0xAA, 0xBB];
    let mut events = erly_trace::events::events(bytes);
    let err = events.next().unwrap().unwrap_err();
    assert!(matches!(err, TraceError::Etf(_)), "got {err:?}");
}

/// Op=1 Drop frame with count 3 -- a frame `events` decodes cleanly,
/// used as the "would have been yielded" tail in the halt tests.
const GOOD_DROP_FRAME: &[u8] = &[0x01, 0x00, 0x00, 0x00, 0x03];

fn assert_halts_then_stays_done(bytes: &[u8]) -> TraceError {
    let mut events = erly_trace::events::events(bytes);
    let first = events.next().expect("first item should be the error");
    let err = match first {
        Err(e) => e,
        Ok(ev) => panic!("first item should be Err, got {ev:?}"),
    };
    // The halt is terminal, not a one-shot skip: every subsequent call
    // returns None, so a caller that keeps polling never sees the
    // frame behind the error.
    for call in 0..3 {
        let next = events.next();
        assert!(
            next.is_none(),
            "call {call} after the error should be None, got {next:?}"
        );
    }
    err
}

#[test]
fn events_halts_after_etf_decode_error() {
    // Frame 0: Op=0, Size=2, body [0xAA, 0xBB] -- not valid ETF.
    // The fail-fast contract says the iterator must stop after the
    // decode error, not yield the Drop frame behind it.
    let bad_frame: &[u8] = &[0x00, 0x00, 0x00, 0x00, 0x02, 0xAA, 0xBB];
    let err = assert_halts_then_stays_done(&[bad_frame, GOOD_DROP_FRAME].concat());
    assert!(matches!(err, TraceError::Etf(_)), "got {err:?}");
}

#[test]
fn events_halts_after_projection_error() {
    // Frame 0: Op=0 carrying well-formed ETF that is not a trace term
    // (the bare atom `nonsense`), so framing and ETF decode both
    // succeed and only `parse_event` fails. That is the third error
    // path, distinct from framing and from ETF decode; pin the exact
    // projection error, matching the direct control above.
    let body: &[u8] = &[
        0x83, 0x77, 0x08, b'n', b'o', b'n', b's', b'e', b'n', b's', b'e',
    ];
    let mut bad_frame = vec![0x00];
    bad_frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    bad_frame.extend_from_slice(body);
    let err = assert_halts_then_stays_done(&[&bad_frame[..], GOOD_DROP_FRAME].concat());
    assert_eq!(
        err,
        TraceError::UnknownTraceShape {
            term: TermDescription::Atom("nonsense".to_owned()),
        }
    );
}

#[test]
fn events_halts_after_framing_error() {
    // Frame 0: Op=0 declaring a 16-byte body but only 2 bytes follow.
    // Frames::next already sets pos=end here; the assertion pins that
    // the terminal state survives the extra polls too.
    let truncated: &[u8] = &[0x00, 0x00, 0x00, 0x00, 0x10, 0xAA, 0xBB];
    let err = assert_halts_then_stays_done(truncated);
    assert!(
        matches!(err, TraceError::TruncatedFrameBody { .. }),
        "got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// TimestampUnit conversion helpers
// ---------------------------------------------------------------------------

use erly_trace::events::TimestampUnit;

#[test]
fn timestamp_unit_microsecond_to_microseconds() {
    assert_eq!(
        TimestampUnit::Microsecond.delta_to_microseconds(1000),
        Some(1000)
    );
    assert_eq!(
        TimestampUnit::Microsecond.delta_to_microseconds(-42),
        Some(-42)
    );
    assert_eq!(TimestampUnit::Microsecond.delta_to_microseconds(0), Some(0));
}

#[test]
fn timestamp_unit_microsecond_to_nanoseconds() {
    assert_eq!(
        TimestampUnit::Microsecond.delta_to_nanoseconds(1),
        Some(1_000)
    );
    assert_eq!(
        TimestampUnit::Microsecond.delta_to_nanoseconds(-5),
        Some(-5_000)
    );
    assert_eq!(TimestampUnit::Microsecond.delta_to_nanoseconds(0), Some(0));
}

#[test]
fn timestamp_unit_microsecond_to_nanoseconds_saturates() {
    assert_eq!(
        TimestampUnit::Microsecond.delta_to_nanoseconds(i64::MAX),
        Some(i64::MAX)
    );
    assert_eq!(
        TimestampUnit::Microsecond.delta_to_nanoseconds(i64::MIN),
        Some(i64::MIN)
    );
}

#[test]
fn timestamp_unit_nanosecond_to_microseconds() {
    assert_eq!(
        TimestampUnit::Nanosecond.delta_to_microseconds(1_000),
        Some(1)
    );
    assert_eq!(
        TimestampUnit::Nanosecond.delta_to_microseconds(999),
        Some(0)
    );
    assert_eq!(
        TimestampUnit::Nanosecond.delta_to_microseconds(-3_000),
        Some(-3)
    );
}

#[test]
fn timestamp_unit_nanosecond_to_nanoseconds() {
    assert_eq!(
        TimestampUnit::Nanosecond.delta_to_nanoseconds(500),
        Some(500)
    );
    assert_eq!(TimestampUnit::Nanosecond.delta_to_nanoseconds(0), Some(0));
}

#[test]
fn timestamp_unit_native_monotonic_returns_none() {
    assert_eq!(
        TimestampUnit::NativeMonotonic.delta_to_microseconds(100),
        None
    );
    assert_eq!(
        TimestampUnit::NativeMonotonic.delta_to_nanoseconds(100),
        None
    );
    // Even zero: None, because the unit is unresolved.
    assert_eq!(
        TimestampUnit::NativeMonotonic.delta_to_microseconds(0),
        None
    );
    assert_eq!(TimestampUnit::NativeMonotonic.delta_to_nanoseconds(0), None);
}

// ---------------------------------------------------------------------------
// Programmatic constructors: TraceEvent, TraceMessage, SeqTraceMessage
// ---------------------------------------------------------------------------

use erly_trace::events::{
    SeqEndpoint, SeqLabel, SeqSerial, SeqTraceInfo, SeqTraceMessage, TraceMessage,
};

fn make_tracee() -> erly_trace::events::Tracee {
    let node = Atom::from_str("nonode@nohost").unwrap();
    erly_trace::events::Tracee::Pid(Pid::new(node, 1, 0, 1))
}

#[test]
fn trace_event_trace_constructor() {
    let tracee = make_tracee();
    let event = erly_trace::events::TraceEventKind::Exit {
        reason: Term::Atom(Atom::from_str("normal").unwrap()),
    };
    let msg = TraceMessage::new(tracee.clone(), event.clone(), None, None);
    assert_eq!(msg.tracee, tracee);
    assert_eq!(msg.timestamp, None);
    assert!(matches!(
        msg.event,
        erly_trace::events::TraceEventKind::Exit { .. }
    ));

    let ev = TraceEvent::trace(msg);
    assert!(matches!(ev, TraceEvent::Trace(_)));
}

#[test]
fn trace_event_trace_constructor_with_timestamp() {
    let tracee = make_tracee();
    let event = erly_trace::events::TraceEventKind::Exit {
        reason: Term::Atom(Atom::from_str("normal").unwrap()),
    };
    let ts = Timestamp::Monotonic(12345);
    let msg = TraceMessage::new(tracee, event, Some(ts.clone()), None);
    assert_eq!(msg.timestamp, Some(ts));
}

#[test]
fn trace_event_seq_trace_constructor() {
    let label = SeqLabel(Term::Integer(42));
    let serial = SeqSerial {
        previous: 0,
        current: 1,
    };
    let node = Atom::from_str("nonode@nohost").unwrap();
    let from = SeqEndpoint::Pid(Pid::new(node.clone(), 1, 0, 1));
    let to = SeqEndpoint::Pid(Pid::new(node, 2, 0, 1));
    let msg_term = Term::Atom(Atom::from_str("hello").unwrap());
    let info = SeqTraceInfo::Send {
        serial,
        from,
        to,
        message: msg_term,
    };

    let seq_msg = SeqTraceMessage::new(label.clone(), info, None);
    assert_eq!(seq_msg.label, label);
    assert_eq!(seq_msg.timestamp, None);
    assert!(matches!(seq_msg.info, SeqTraceInfo::Send { .. }));

    let ev = TraceEvent::seq_trace(seq_msg);
    assert!(matches!(ev, TraceEvent::SeqTrace(_)));
}

#[test]
fn seq_trace_message_new_with_timestamp() {
    let label = SeqLabel(Term::Integer(0));
    let serial = SeqSerial {
        previous: 5,
        current: 6,
    };
    let node = Atom::from_str("nonode@nohost").unwrap();
    let endpoint = SeqEndpoint::Pid(Pid::new(node, 1, 0, 1));
    let info = SeqTraceInfo::Print {
        serial,
        from: endpoint,
        info: Term::Atom(Atom::from_str("ok").unwrap()),
    };
    let ts = Timestamp::NowStyle {
        mega_seconds: 1,
        seconds: 2,
        micro_seconds: 3,
    };
    let msg = SeqTraceMessage::new(label, info, Some(ts.clone()));
    assert_eq!(msg.timestamp, Some(ts));
}

// ---------------------------------------------------------------------------
// GC known-key with wrong type goes to extra, not silently dropped
// ---------------------------------------------------------------------------

#[test]
fn gc_known_key_wrong_type_goes_to_extra() {
    // heap_size with a non-integer value: should land in GcInfo::extra, not
    // silently discarded (the parser routes every key whose value type does
    // not match its typed field to `extra`, not just unknown keys).
    let proplist = proper_list(vec![
        tuple(vec![atom("heap_size"), atom("not_an_integer")]),
        tuple(vec![atom("stack_size"), Term::SmallInteger(10)]),
    ]);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("gc_minor_start"),
        proplist,
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::GcMinorStart { info } => {
                // heap_size was non-integer: field stays None but the entry
                // must appear in extra.
                assert!(
                    info.heap_size.is_none(),
                    "heap_size should be None for non-integer value"
                );
                assert_eq!(
                    info.stack_size,
                    Some(10),
                    "stack_size (valid integer) must be lifted"
                );
                assert_eq!(
                    info.extra.len(),
                    1,
                    "non-integer heap_size must appear in extra, got {:?}",
                    info.extra
                );
                assert_eq!(
                    info.extra[0].0.as_str(),
                    "heap_size",
                    "extra entry should carry the key"
                );
                assert_eq!(
                    info.extra[0].1,
                    atom("not_an_integer"),
                    "extra entry should preserve the supplied term value"
                );
            }
            other => panic!("expected GcMinorStart, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// seq_trace parse error paths
// ---------------------------------------------------------------------------

#[test]
fn seq_trace_non_integer_label() {
    // The label is an arbitrary term since OTP 21; an atom label decodes
    // as the term.
    let t = tuple(vec![
        atom("seq_trace"),
        atom("not_an_integer"),
        print_info(),
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::SeqTrace(ref m) => match &m.info {
            SeqTraceInfo::Print { .. } => {}
            other => panic!("expected Print info, got {other:?}"),
        },
        other => panic!("expected SeqTrace, got {other:?}"),
    }
}

#[test]
fn seq_trace_too_short() {
    // {seq_trace} -- not enough elements.
    let t = tuple(vec![atom("seq_trace")]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(
            err,
            TraceError::InvalidTagPayload {
                tag: "seq_trace",
                ..
            }
        ),
        "expected InvalidTagPayload for short seq_trace tuple, got {err:?}"
    );
}

#[test]
fn seq_trace_malformed_serial() {
    // {seq_trace, 1, {send, not_a_serial_pair, from, to, msg}}
    // serial must be {PrevSerial, ThisSerial}; the diagnostic names the
    // serial field specifically.
    let info = tuple(vec![
        atom("send"),
        atom("not_a_pair"),
        atom("from"),
        atom("to"),
        atom("msg"),
    ]);
    let t = tuple(vec![atom("seq_trace"), Term::SmallInteger(1), info]);
    let err = parse_event(t).unwrap_err();
    match err {
        TraceError::InvalidTagPayload { tag, detail } => {
            assert_eq!(tag, "seq_serial", "got {detail}");
            assert_eq!(detail, "serial is not a 2-tuple");
        }
        other => panic!("expected InvalidTagPayload for malformed serial, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// SendTarget variants beyond Pid
// ---------------------------------------------------------------------------

#[test]
fn happy_send_to_registered_name() {
    // {trace, Pid, send, Msg, my_server} -- RegisteredName target.
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("send"),
        atom("hello"),
        atom("my_server"),
    ]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(
            ev,
            TraceEvent::Trace(ref m) if matches!(
                m.event,
                TraceEventKind::Send { to: erly_trace::events::SendTarget::RegisteredName(_), .. }
            )
        ),
        "expected Send with RegisteredName target, got {ev:?}"
    );
}

#[test]
fn happy_send_to_registered_on_node() {
    // {trace, Pid, send, Msg, {my_server, 'node@host'}} -- RegisteredOnNode.
    let target = tuple(vec![atom("my_server"), atom("node@host")]);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("send"),
        atom("hello"),
        target,
    ]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(
            ev,
            TraceEvent::Trace(ref m) if matches!(
                m.event,
                TraceEventKind::Send {
                    to: erly_trace::events::SendTarget::RegisteredOnNode { .. },
                    ..
                }
            )
        ),
        "expected Send with RegisteredOnNode target, got {ev:?}"
    );
}

// ---------------------------------------------------------------------------
// ExceptionClass::Other
// ---------------------------------------------------------------------------

#[test]
fn exception_from_other_class() {
    // exception_from with an unrecognised exception class atom.
    let mfa = tuple(vec![atom("foo"), atom("bar"), Term::SmallInteger(1)]);
    let class_val = tuple(vec![atom("unknown_class"), atom("reason")]);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("exception_from"),
        mfa,
        class_val,
    ]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(
            ev,
            TraceEvent::Trace(ref m) if matches!(
                m.event,
                TraceEventKind::ExceptionFrom {
                    class: erly_trace::events::ExceptionClass::Other(_),
                    ..
                }
            )
        ),
        "expected ExceptionFrom with Other class, got {ev:?}"
    );
}

// ---------------------------------------------------------------------------
// Port as tracee
// ---------------------------------------------------------------------------

fn port_term() -> Term {
    use erly_symbols::Port;
    let node = Atom::from_str("nonode@nohost").unwrap();
    Term::Port(Port::new(node, 42, 1))
}

#[test]
fn port_tracee_gc_minor_start() {
    // Port as tracee with a GC tag: this pins the outer-tracee
    // acceptance path (Tracee::Port). The GC payload projection is
    // shared with pid tracees and covered by the pid gc tests; the
    // tracee/tag admission question is not what this test establishes.
    let proplist = proper_list(vec![tuple(vec![
        atom("heap_size"),
        Term::SmallInteger(100),
    ])]);
    let t = tuple(vec![
        atom("trace"),
        port_term(),
        atom("gc_minor_start"),
        proplist,
    ]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(
            ev,
            TraceEvent::Trace(ref m) if matches!(m.tracee, Tracee::Port(_))
        ),
        "expected Port tracee, got {ev:?}"
    );
}

#[test]
fn port_tracee_open() {
    // {trace, Port, open, Pid, Driver} -- PortOpen tag with port tracee.
    let connected = Pid::new(Atom::from_str("nonode@nohost").unwrap(), 2, 0, 1);
    let t = tuple(vec![
        atom("trace"),
        port_term(),
        atom("open"),
        Term::Pid(connected.clone()),
        atom("my_driver"),
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => {
            assert!(
                matches!(m.tracee, Tracee::Port(_)),
                "expected Port tracee, got {:?}",
                m.tracee
            );
            match &m.event {
                TraceEventKind::PortOpen {
                    connected_pid,
                    driver,
                } => {
                    assert_eq!(connected_pid, &connected, "supplied connected pid");
                    assert_eq!(driver.as_str(), "my_driver", "supplied driver");
                }
                other => panic!("expected PortOpen, got {other:?}"),
            }
        }
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// PortRunningWhat variants
// ---------------------------------------------------------------------------

#[test]
fn port_in_callback_atom() {
    // {trace, Port, in, command} -- PortRunningWhat::Callback.
    let t = tuple(vec![
        atom("trace"),
        port_term(),
        atom("in"),
        atom("command"),
    ]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(
            ev,
            TraceEvent::Trace(ref m) if matches!(
                m.event,
                TraceEventKind::PortIn {
                    what: erly_trace::events::PortRunningWhat::Callback(_)
                }
            )
        ),
        "expected PortIn with Callback what, got {ev:?}"
    );
}

#[test]
fn port_in_integer_zero_yields_idle() {
    // {trace, Port, in, 0} -- normal scheduling path via trace_sched_ports
    // at erl_trace.c:2300 and erl_port_task.c:1715.
    // PortRunningWhat::Idle (integer 0 on the wire).
    let t = tuple(vec![
        atom("trace"),
        port_term(),
        atom("in"),
        Term::SmallInteger(0),
    ]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(
            ev,
            TraceEvent::Trace(ref m) if matches!(
                m.event,
                TraceEventKind::PortIn {
                    what: erly_trace::events::PortRunningWhat::Idle
                }
            )
        ),
        "expected PortIn with Idle, got {ev:?}"
    );
}

#[test]
fn port_out_integer_zero_yields_idle() {
    // {trace, Port, out, 0} -- normal scheduling path, erl_port_task.c:1112.
    let t = tuple(vec![
        atom("trace"),
        port_term(),
        atom("out"),
        Term::SmallInteger(0),
    ]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(
            ev,
            TraceEvent::Trace(ref m) if matches!(
                m.event,
                TraceEventKind::PortOut {
                    what: erly_trace::events::PortRunningWhat::Idle
                }
            )
        ),
        "expected PortOut with Idle, got {ev:?}"
    );
}

#[test]
fn port_in_port_term_is_invalid() {
    // A port term as the `where` argument is dead code -- no OTP call site
    // passes a port here. Verify it surfaces as InvalidTagPayload rather
    // than silently producing a variant that OTP never emits.
    let t = tuple(vec![atom("trace"), port_term(), atom("in"), port_term()]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(
            err,
            TraceError::InvalidTagPayload {
                tag: "port_running",
                ..
            }
        ),
        "expected InvalidTagPayload for port term in port running, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// SeqEndpoint variants
// ---------------------------------------------------------------------------

#[test]
fn seq_trace_send_with_pid_endpoints() {
    // {seq_trace, 1, {send, {0, 1}, From, To, Msg}} with distinct Pid
    // endpoints, so swapping `from` and `to` cannot pass.
    let serial = tuple(vec![Term::SmallInteger(0), Term::SmallInteger(1)]);
    let from_pid = Pid::new(Atom::from_str("nonode@nohost").unwrap(), 1, 0, 1);
    let to_pid = Pid::new(Atom::from_str("nonode@nohost").unwrap(), 2, 0, 1);
    let info = tuple(vec![
        atom("send"),
        serial,
        Term::Pid(from_pid.clone()),
        Term::Pid(to_pid.clone()),
        atom("hello"),
    ]);
    let t = tuple(vec![atom("seq_trace"), Term::SmallInteger(1), info]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(ev, TraceEvent::SeqTrace(_)),
        "expected SeqTrace, got {ev:?}"
    );
    match ev {
        TraceEvent::SeqTrace(msg) => match msg.info {
            erly_trace::events::SeqTraceInfo::Send {
                serial,
                from,
                to,
                message,
            } => {
                assert_eq!(from, erly_trace::events::SeqEndpoint::Pid(from_pid));
                assert_eq!(to, erly_trace::events::SeqEndpoint::Pid(to_pid));
                assert_eq!(serial.previous, 0);
                assert_eq!(serial.current, 1);
                assert_eq!(message, atom("hello"));
                assert_eq!(
                    msg.label,
                    erly_trace::events::SeqLabel(Term::SmallInteger(1))
                );
            }
            other => panic!("expected SeqTraceInfo::Send, got {other:?}"),
        },
        _ => unreachable!(),
    }
}

#[test]
fn seq_trace_send_with_node_atom_endpoints() {
    // Bare atoms in the endpoint grammar decode as node names
    // (SeqEndpoint::Node), not registered names: {seq_trace, 1,
    // {send, {0, 1}, my_server, my_client, msg}}.
    let serial = tuple(vec![Term::SmallInteger(0), Term::SmallInteger(1)]);
    let info = tuple(vec![
        atom("send"),
        serial,
        atom("my_server"),
        atom("my_client"),
        atom("hello"),
    ]);
    let t = tuple(vec![atom("seq_trace"), Term::SmallInteger(1), info]);
    let ev = parse_event(t).unwrap();
    assert!(
        matches!(ev, TraceEvent::SeqTrace(_)),
        "expected SeqTrace, got {ev:?}"
    );
    match ev {
        TraceEvent::SeqTrace(msg) => match msg.info {
            erly_trace::events::SeqTraceInfo::Send { from, to, .. } => {
                assert_eq!(
                    from,
                    erly_trace::events::SeqEndpoint::Node(Atom::from_str("my_server").unwrap())
                );
                assert_eq!(
                    to,
                    erly_trace::events::SeqEndpoint::Node(Atom::from_str("my_client").unwrap())
                );
            }
            other => panic!("expected SeqTraceInfo::Send, got {other:?}"),
        },
        _ => unreachable!(),
    }
}

#[test]
fn spawn_with_non_pid_child_names_the_event_tag() {
    // {trace, Pid, spawn, not_a_pid, {m, f, 0}}: the nested pid
    // conversion error must name the enclosing event tag, not a
    // generic "pid" label that loses the event context.
    let mfa = tuple(vec![atom("m"), atom("f"), Term::SmallInteger(0)]);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("spawn"),
        atom("not_a_pid"),
        mfa,
    ]);
    let err = parse_event(t).unwrap_err();
    match err {
        TraceError::InvalidTagPayload { tag, detail } => {
            assert_eq!(tag, "spawn", "the enclosing event tag: {detail}");
            assert_eq!(detail, "expected a pid term");
        }
        other => panic!("expected InvalidTagPayload, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// integer arity (MfaArgs::Arity) on call tag
// ---------------------------------------------------------------------------

#[test]
fn happy_call_with_integer_arity() {
    // {trace, Pid, call, {lists, seq, 2}} -- arity as integer, not arg list.
    // parse_mfa_with_args accepts both; verify the integer path works for call.
    let mfa = tuple(vec![atom("lists"), atom("seq"), Term::SmallInteger(2)]);
    let t = tuple(vec![atom("trace"), pid_term(), atom("call"), mfa]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::Call { mfa, args, .. } => {
                assert_eq!(mfa.arity, 2, "arity should be 2");
                assert!(
                    args.is_none(),
                    "integer arity form must yield args == None, got {args:?}"
                );
            }
            other => panic!("expected Call, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// gc_max_heap_size typed field
//
// OTP emits {trace, Pid, gc_max_heap_size, Info} when a process with
// max_heap_size set exceeds the limit during GC (erl_gc.c:3767,
// trace.erl:581-586).
// ---------------------------------------------------------------------------

#[test]
fn gc_max_heap_size_parses_as_typed_event() {
    // The tag projects into GcMaxHeapSize with the shared GcInfo fields.
    let proplist = proper_list(vec![
        tuple(vec![atom("heap_size"), Term::Integer(4096)]),
        tuple(vec![atom("old_heap_size"), Term::SmallInteger(0)]),
        tuple(vec![atom("stack_size"), Term::SmallInteger(8)]),
        tuple(vec![atom("recent_size"), Term::SmallInteger(0)]),
        tuple(vec![atom("mbuf_size"), Term::SmallInteger(0)]),
    ]);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("gc_max_heap_size"),
        proplist,
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::GcMaxHeapSize { info } => {
                assert_eq!(info.heap_size, Some(4096));
                assert_eq!(info.stack_size, Some(8));
            }
            other => panic!("expected GcMaxHeapSize, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// GcInfo typed heap_block_size / old_heap_block_size fields
//
// OTP always emits both keys in the GC info proplist (erl_gc.c:3631-3632).
// Previously they fell to GcInfo::extra; now they are typed fields.
// ---------------------------------------------------------------------------

#[test]
fn gc_info_heap_block_size_is_typed() {
    let proplist = proper_list(vec![
        tuple(vec![atom("heap_size"), Term::SmallInteger(100)]),
        tuple(vec![atom("heap_block_size"), Term::Integer(1024)]),
        tuple(vec![atom("old_heap_size"), Term::SmallInteger(50)]),
        tuple(vec![atom("old_heap_block_size"), Term::Integer(2048)]),
        tuple(vec![atom("stack_size"), Term::SmallInteger(10)]),
        tuple(vec![atom("recent_size"), Term::SmallInteger(5)]),
        tuple(vec![atom("mbuf_size"), Term::SmallInteger(0)]),
    ]);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("gc_minor_start"),
        proplist,
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::GcMinorStart { info } => {
                assert_eq!(
                    info.heap_block_size,
                    Some(1024),
                    "heap_block_size must be a typed field, not in extra"
                );
                assert_eq!(
                    info.old_heap_block_size,
                    Some(2048),
                    "old_heap_block_size must be a typed field, not in extra"
                );
                assert!(
                    info.extra.is_empty(),
                    "no leftover entries in extra, got {:?}",
                    info.extra
                );
            }
            other => panic!("expected GcMinorStart, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// seq_serial and seq_trace label overflow
// ---------------------------------------------------------------------------

#[test]
fn seq_serial_previous_bigint_overflow_is_integer_overflow_not_invalid_payload() {
    // A BigInt exceeding u64 in the `previous` slot of {PrevSerial, ThisSerial}.
    // Must produce IntegerOverflow, not InvalidTagPayload.
    let big = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01], // 9 bytes > u64
    });
    let serial_pair = Term::Tuple(vec![big, Term::SmallInteger(0)]);
    let info = tuple(vec![
        atom("send"),
        serial_pair,
        atom("from"),
        atom("to"),
        atom("msg"),
    ]);
    let t = tuple(vec![atom("seq_trace"), Term::SmallInteger(1), info]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(err, TraceError::IntegerOverflow { .. }),
        "expected IntegerOverflow for overflowing seq_serial previous, got {err:?}"
    );
}

#[test]
fn seq_serial_current_bigint_overflow_is_integer_overflow_not_invalid_payload() {
    // A BigInt exceeding u64 in the `current` slot of {PrevSerial, ThisSerial}.
    let big = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01],
    });
    let serial_pair = Term::Tuple(vec![Term::SmallInteger(0), big]);
    let info = tuple(vec![
        atom("send"),
        serial_pair,
        atom("from"),
        atom("to"),
        atom("msg"),
    ]);
    let t = tuple(vec![atom("seq_trace"), Term::SmallInteger(1), info]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(err, TraceError::IntegerOverflow { .. }),
        "expected IntegerOverflow for overflowing seq_serial current, got {err:?}"
    );
}

#[test]
fn seq_trace_label_beyond_i64_is_preserved() {
    // OTP 21+ lifted the small-signed-integer restriction: the label
    // component is a term (seq_trace.erl set_token(label, ...)). A BigInt
    // exceeding i64 range decodes as the term instead of being rejected.
    let big = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80], // 2^63 overflows i64
    });
    let t = tuple(vec![atom("seq_trace"), big.clone(), print_info()]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::SeqTrace(ref m) => assert_eq!(m.label.0, big),
        other => panic!("expected SeqTrace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Send PAM result
// ---------------------------------------------------------------------------

/// 5-element send tuple: no PamResult -- pam_result must be None.
/// Standard form: {trace, Pid, send, Msg, To}
#[test]
fn send_5el_no_pam_result_is_none() {
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("send"),
        atom("hello"),
        pid_term(),
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::Send { pam_result, .. } => {
                assert!(
                    pam_result.is_none(),
                    "expected pam_result = None for 5-element send, got {pam_result:?}"
                );
            }
            other => panic!("expected Send, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

/// 6-element send tuple: PamResult present -- must be captured.
/// PAM form: {trace, Pid, send, Msg, To, PamResult}
/// (OTP erl_trace.c:769-774 / send_to_tracer_nif_raw:3252-3278)
#[test]
fn send_6el_pam_result_is_captured() {
    let pam_val = atom("matched");
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("send"),
        atom("hello"),
        pid_term(),
        pam_val.clone(),
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::Send { pam_result, .. } => {
                assert_eq!(
                    *pam_result,
                    Some(pam_val),
                    "expected pam_result = Some(matched) for 6-element send"
                );
            }
            other => panic!("expected Send, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// GcInfo u64 strict overflow
// ---------------------------------------------------------------------------

/// A BigInt exceeding u64 range on a gc_info u64 field must surface
/// as IntegerOverflow, not silently drop to GcInfo::extra.
#[test]
fn gc_info_heap_size_bigint_overflow_surfaces_integer_overflow() {
    // 9 magnitude bytes: value > u64::MAX.
    let big = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01],
    });
    let proplist = proper_list(vec![tuple(vec![atom("heap_size"), big])]);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("gc_minor_start"),
        proplist,
    ]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(
            err,
            TraceError::IntegerOverflow {
                context: "gc_info heap_size",
                ..
            }
        ),
        "expected IntegerOverflow for overflowing gc_info heap_size, got {err:?}"
    );
}

/// A non-integer value on a gc_info u64 field still goes to
/// GcInfo::extra (not an overflow -- field is absent, not corrupted).
#[test]
fn gc_info_heap_size_non_integer_goes_to_extra() {
    let proplist = proper_list(vec![tuple(vec![atom("heap_size"), atom("not_an_integer")])]);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("gc_minor_start"),
        proplist,
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::GcMinorStart { info } => {
                assert!(info.heap_size.is_none(), "heap_size should be None");
                assert_eq!(info.extra.len(), 1, "non-integer must appear in extra");
            }
            other => panic!("expected GcMinorStart, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// Timestamp Display (NowStyle overflow bound)
// ---------------------------------------------------------------------------

#[test]
fn timestamp_now_style_display_does_not_overflow_at_u32_max() {
    // Display multiplies mega_seconds by 1e12 in a fixed-width integer.
    // u32::MAX mega-seconds scales to ~4.29e21 microseconds, which exceeds
    // u64::MAX (~1.84e19). The render must not overflow for any accepted
    // u32 input; widen the intermediate.
    let ts = Timestamp::NowStyle {
        mega_seconds: u32::MAX,
        seconds: 0,
        micro_seconds: 0,
    };
    // 4_294_967_295 * 1_000_000_000_000 us = 4_294_967_295_000_000_000_000 us
    // secs = total_us / 1_000_000 = 4_294_967_295_000_000
    // frac = total_us % 1_000_000 = 0
    assert_eq!(ts.to_string(), "4294967295000000.000000");

    // With a fractional and seconds component to exercise the frac path.
    let ts2 = Timestamp::NowStyle {
        mega_seconds: u32::MAX,
        seconds: 7,
        micro_seconds: 123_456,
    };
    // total_us = 4_294_967_295_000_000_000_000 + 7_000_000 + 123_456
    //          = 4_294_967_295_000_007_123_456
    // secs = 4_294_967_295_000_007, frac = 123_456
    assert_eq!(ts2.to_string(), "4294967295000007.123456");
}

// ---------------------------------------------------------------------------
// Iterator contracts
// ---------------------------------------------------------------------------

#[test]
fn public_iterators_are_fused() {
    // The four events-module iterators are terminal once they return
    // None: the fail-fast pair latch a `done` flag (or park `pos` at
    // end-of-input) on the first error, and the resync pair latch
    // `done` when the scanner runs out of input. The halt tests above
    // observe that behaviour; `FusedIterator` makes it a contract, so
    // an adaptor that relies on fusing is sound against this crate.
    fn assert_fused<I: std::iter::FusedIterator>(_it: I) {}

    let bytes: &[u8] = &[];
    assert_fused(erly_trace::events::frames(bytes));
    assert_fused(erly_trace::events::events(bytes));
    assert_fused(erly_trace::events::iter_frames(bytes));
    assert_fused(erly_trace::events::event_stream(bytes));

    // Behavioural check behind the trait bound: repeated polls after
    // exhaustion stay None.
    let mut it = erly_trace::events::frames(bytes);
    assert!(it.next().is_none() && it.next().is_none());
    let mut it = erly_trace::events::events(bytes);
    assert!(it.next().is_none() && it.next().is_none());
    let mut it = erly_trace::events::iter_frames(bytes);
    assert!(it.next().is_none() && it.next().is_none());
    let mut it = erly_trace::events::event_stream(bytes);
    assert!(it.next().is_none() && it.next().is_none());
}

// ---------------------------------------------------------------------------
// Scheduler-id trailing element (scheduler_id trace flag)
// ---------------------------------------------------------------------------

#[test]
fn send_with_match_spec_and_scheduler_id_seven_elements() {
    // Runtime-confirmed against pinned OTP 29.1.2:
    //   trace_pattern(send, [{['_','_'],[],[{message,marker}]}], []),
    //   trace(Self, true, [send, scheduler_id, {tracer, _}]),
    // emits {trace, Self, send, hello, Self, marker, 1} -- the match-spec
    // result is appended before the scheduler id.
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("send"),
        atom("hello"),
        pid_term(),
        atom("marker"),
        Term::Integer(3),
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => {
            assert_eq!(m.scheduler_id, Some(3), "scheduler id from the 7th element");
            match &m.event {
                TraceEventKind::Send {
                    pam_result: Some(pam),
                    ..
                } => {
                    assert_eq!(
                        *pam,
                        Term::Atom(erly_symbols::Atom::from_str("marker").unwrap())
                    );
                }
                other => panic!("expected Send with pam marker, got {other:?}"),
            }
        }
        other => panic!("expected Trace, got {other:?}"),
    }
}

#[test]
fn receive_with_match_spec_and_scheduler_id_six_elements() {
    // {trace, Pid, 'receive', Msg, Pam, SchedulerId}: previously rejected
    // as "unexpected payload arity"; it is the stock shape for a capture
    // with a receive match spec and the scheduler_id flag.
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("receive"),
        atom("real_msg"),
        atom("nonode@nohost"),
        Term::Integer(3),
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => {
            assert_eq!(m.scheduler_id, Some(3));
            match &m.event {
                TraceEventKind::Receive {
                    message: ReceiveMessage::Arrived(inner),
                    pam_result: Some(pam),
                } => {
                    assert_eq!(
                        *inner,
                        Term::Atom(erly_symbols::Atom::from_str("real_msg").unwrap())
                    );
                    assert_eq!(
                        *pam,
                        Term::Atom(erly_symbols::Atom::from_str("nonode@nohost").unwrap())
                    );
                }
                other => panic!("expected Arrived with pam, got {other:?}"),
            }
        }
        other => panic!("expected Trace, got {other:?}"),
    }
}

#[test]
fn gc_event_with_scheduler_id() {
    // Non-PAM tags can carry only the scheduler id as an extra element.
    let gc_info = list(vec![tuple(vec![atom("heap_size"), Term::Integer(233)])]);
    let t = tuple(vec![
        atom("trace_ts"),
        pid_term(),
        atom("gc_minor_start"),
        gc_info,
        Term::Integer(3),
        tuple(vec![Term::Integer(1), Term::Integer(2), Term::Integer(3)]),
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => {
            assert_eq!(m.scheduler_id, Some(3));
            assert!(matches!(m.event, TraceEventKind::GcMinorStart { .. }));
        }
        other => panic!("expected Trace, got {other:?}"),
    }
}

#[test]
fn gc_event_with_two_trailing_elements_is_rejected() {
    // OTP 29.1.2 appends at most one scheduler id; two trailing elements
    // on a non-PAM tag are not stock output.
    let gc_info = list(vec![tuple(vec![atom("heap_size"), Term::Integer(233)])]);
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("gc_minor_start"),
        gc_info,
        Term::Integer(3),
        Term::Integer(4),
    ]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(err, TraceError::UnknownTraceShape { .. }),
        "expected UnknownTraceShape for two trailing elements, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// send_to_non_existing_process keeps the optional match-spec result
// ---------------------------------------------------------------------------

#[test]
fn send_to_non_existing_with_pam_result() {
    // The missing-process branch runs the same match-spec machinery as
    // send (erl_trace.c), so the 6-element form carries the result.
    let t = tuple(vec![
        atom("trace"),
        pid_term(),
        atom("send_to_non_existing_process"),
        atom("hello"),
        pid_term(),
        atom("marker"),
    ]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::Trace(ref m) => match &m.event {
            TraceEventKind::SendToNonExistingProcess {
                pam_result: Some(pam),
                ..
            } => {
                assert_eq!(
                    *pam,
                    Term::Atom(erly_symbols::Atom::from_str("marker").unwrap())
                );
            }
            other => panic!("expected SendToNonExistingProcess with pam, got {other:?}"),
        },
        other => panic!("expected Trace, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Sequential trace completeness and endpoints
// ---------------------------------------------------------------------------

#[test]
fn seq_trace_send_with_bare_atom_endpoint_is_a_node() {
    // A bare atom in the sequential endpoint grammar is a node name
    // (seq_trace.erl: "a node name represented as an atom"); the
    // distributed emitters forward the sysname here. It is not a local
    // process registration.
    let serial = tuple(vec![Term::SmallInteger(0), Term::SmallInteger(1)]);
    let info = tuple(vec![
        atom("send"),
        serial,
        atom("other@host"),
        pid_term(),
        atom("hello"),
    ]);
    let t = tuple(vec![atom("seq_trace"), Term::Integer(1), info]);
    let ev = parse_event(t).unwrap();
    match ev {
        TraceEvent::SeqTrace(ref msg) => match &msg.info {
            SeqTraceInfo::Send { from, .. } => match from {
                SeqEndpoint::Node(name) => {
                    assert_eq!(name.as_str(), "other@host");
                }
                other => panic!("expected Node endpoint, got {other:?}"),
            },
            other => panic!("expected Send info, got {other:?}"),
        },
        other => panic!("expected SeqTrace, got {other:?}"),
    }
}

#[test]
fn seq_trace_outer_five_elements_rejected() {
    // OTP builds exactly three elements plus an optional timestamp; a
    // fifth element would be silently dropped from an accepted event.
    let t = tuple(vec![
        atom("seq_trace"),
        Term::Integer(1),
        print_info(),
        tuple(vec![Term::Integer(1), Term::Integer(2), Term::Integer(3)]),
        atom("trailing"),
    ]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(
            err,
            TraceError::InvalidTagPayload {
                tag: "seq_trace",
                ..
            }
        ),
        "expected InvalidTagPayload for a 5-element seq_trace, got {err:?}"
    );
}

#[test]
fn seq_trace_info_six_elements_rejected() {
    let serial = tuple(vec![Term::SmallInteger(0), Term::SmallInteger(1)]);
    let info = tuple(vec![
        atom("send"),
        serial,
        pid_term(),
        pid_term(),
        atom("hello"),
        atom("trailing"),
    ]);
    let t = tuple(vec![atom("seq_trace"), Term::Integer(1), info]);
    let err = parse_event(t).unwrap_err();
    assert!(
        matches!(
            err,
            TraceError::InvalidTagPayload {
                tag: "seq_trace_info",
                ..
            }
        ),
        "expected InvalidTagPayload for a 6-element info tuple, got {err:?}"
    );
}

fn list(els: Vec<Term>) -> Term {
    Term::List {
        elements: els,
        tail: Box::new(Term::Nil),
    }
}

fn print_info() -> Term {
    let serial = tuple(vec![Term::SmallInteger(0), Term::SmallInteger(1)]);
    tuple(vec![
        atom("print"),
        serial,
        pid_term(),
        atom("reserved"),
        atom("info"),
    ])
}
