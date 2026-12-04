//! Term -> [`FprofEvent`] decoder.
//!
//! Mirrors the tag vocabulary in `fprof:trace_handler/4`. The fprof
//! dialect's distinctive shape is the 6-tuple call record carrying a
//! `{cp, CP}` annotation; everything else is a standard `trace_ts`
//! shape.

use crate::events::{ExceptionClass, Timestamp};
use erly_etf::Term;
use erly_symbols::{Atom, Mfa, Pid};

use crate::fprof::error::FprofError;
use crate::fprof::event::{FprofEvent, FprofMfaArgs, GcKind};

/// Decode one ETF term into a typed [`FprofEvent`]. Unknown
/// `trace_ts` tags surface as [`FprofEvent::Unknown`] (preserving
/// the term verbatim) rather than producing an error, so a
/// recording that mostly contains recognised tags is still
/// readable when one frame happens to carry a tag we do not
/// model.
pub(crate) fn parse_event(term: Term, frame_index: usize) -> Result<FprofEvent, FprofError> {
    match parse_event_inner(&term, frame_index)? {
        Some(event) => Ok(event),
        None => Ok(FprofEvent::Unknown { term }),
    }
}

fn parse_event_inner(term: &Term, frame_index: usize) -> Result<Option<FprofEvent>, FprofError> {
    let tuple = match term {
        Term::Tuple(els) => els,
        _ => return Ok(None),
    };
    if tuple.is_empty() {
        return Err(FprofError::FrameShape {
            frame_index,
            detail: "empty tuple".into(),
        });
    }
    let tag = match &tuple[0] {
        Term::Atom(a) => a.as_str(),
        _ => {
            return Err(FprofError::FrameShape {
                frame_index,
                detail: "tag slot is not an atom".into(),
            });
        }
    };

    match tag {
        "trace" => parse_trace(term, tuple, frame_index, false),
        "trace_ts" => parse_trace(term, tuple, frame_index, true),
        "drop" => parse_drop_term(term, tuple, frame_index).map(Some),
        _ => Ok(None),
    }
}

fn parse_drop_term(
    term: &Term,
    tuple: &[Term],
    frame_index: usize,
) -> Result<FprofEvent, FprofError> {
    // {drop, N}
    if tuple.len() == 2
        && let Some(n) = term_to_u32(&tuple[1])
    {
        return Ok(FprofEvent::Drop { dropped: n });
    }
    Err(FprofError::FrameShape {
        frame_index,
        detail: format!("`drop` tuple shape: {term:?}"),
    })
}

fn parse_trace(
    term: &Term,
    tuple: &[Term],
    frame_index: usize,
    has_ts: bool,
) -> Result<Option<FprofEvent>, FprofError> {
    // Minimum payload: {trace[_ts], Pid, Tag, ...} = 3 + at least
    // one payload slot. With `_ts`, timestamp is the last element.
    if tuple.len() < 4 {
        return Err(FprofError::FrameShape {
            frame_index,
            detail: format!("trace tuple has only {} elements", tuple.len()),
        });
    }

    let pid = match &tuple[1] {
        Term::Pid(p) => p.clone(),
        _ => {
            // Not a pid -- might be a port-related event we
            // do not model. Surface as Unknown.
            return Ok(None);
        }
    };
    let inner_tag = match &tuple[2] {
        Term::Atom(a) => a.as_str(),
        _ => {
            return Err(FprofError::FrameShape {
                frame_index,
                detail: "trace event tag is not an atom".into(),
            });
        }
    };

    // fprof always sets the timestamp flag per fprof.erl::trace_flags lines
    // 2140-2148.  Plain `{trace, ...}` tuples (no `_ts` suffix) are not
    // produced by fprof and indicate corrupted or non-fprof input.  Reject
    // them with a typed FrameShape error rather than fabricating a zero
    // timestamp that would silently corrupt timing analysis.
    if !has_ts {
        return Err(FprofError::FrameShape {
            frame_index,
            detail: "trace event lacks _ts suffix (fprof always sets the timestamp flag per \
                     fprof.erl::trace_flags lines 2140-2148; bare trace tuples are not produced)"
                .to_string(),
        });
    }
    let timestamp = parse_timestamp(&tuple[tuple.len() - 1], frame_index)?;

    // Payload index range: [3, payload_end). The timestamp is always
    // the last element (has_ts is enforced above).
    let payload_end = tuple.len() - 1;
    let payload = &tuple[3..payload_end];

    let event = match inner_tag {
        "call" => parse_call(pid, payload, timestamp, frame_index, term),
        "return_to" => {
            parse_single_mfa_or_undefined("return_to", payload, frame_index, term, |target| {
                FprofEvent::ReturnTo {
                    pid: pid.clone(),
                    target,
                    timestamp: timestamp.clone(),
                }
            })
        }
        "in" => parse_single_mfa_or_zero("in", payload, frame_index, term, |mfa| FprofEvent::In {
            pid: pid.clone(),
            mfa,
            timestamp: timestamp.clone(),
        }),
        "out" => {
            parse_single_mfa_or_zero("out", payload, frame_index, term, |mfa| FprofEvent::Out {
                pid: pid.clone(),
                mfa,
                timestamp: timestamp.clone(),
            })
        }
        "gc_minor_start" => parse_gc(pid, GcKind::Minor, true, payload, timestamp, frame_index),
        "gc_minor_end" => parse_gc(pid, GcKind::Minor, false, payload, timestamp, frame_index),
        "gc_major_start" => parse_gc(pid, GcKind::Major, true, payload, timestamp, frame_index),
        "gc_major_end" => parse_gc(pid, GcKind::Major, false, payload, timestamp, frame_index),
        "gc_start" => parse_gc(
            pid,
            GcKind::Unspecified,
            true,
            payload,
            timestamp,
            frame_index,
        ),
        "gc_end" => parse_gc(
            pid,
            GcKind::Unspecified,
            false,
            payload,
            timestamp,
            frame_index,
        ),
        "spawned" => parse_spawn(
            pid,
            payload,
            timestamp,
            frame_index,
            term,
            SpawnDirection::ChildSide,
        ),
        "spawn" => parse_spawn(
            pid,
            payload,
            timestamp,
            frame_index,
            term,
            SpawnDirection::ParentSide,
        ),
        "exception_from" => parse_exception_from(pid, payload, timestamp, frame_index, term),
        "exit" => parse_exit(pid, payload, timestamp, frame_index, term),
        _ => return Ok(None),
    }?;
    Ok(Some(event))
}

fn parse_call(
    pid: Pid,
    payload: &[Term],
    timestamp: Timestamp,
    frame_index: usize,
    _term: &Term,
) -> Result<FprofEvent, FprofError> {
    // fprof's call payload: [MFA-or-MFArgs, {cp, CP_or_undefined}].
    //
    // fprof always injects the `{cp, _}` annotation via the match spec at
    // fprof.erl:2125, so the canonical payload is exactly 2 elements.  A
    // 1-element payload (no `{cp, _}`) means the frame was produced by a
    // different tracer or a hand-crafted trace file; OTP's `fprof.erl:2345-
    // 2350` throws `{incorrect_trace_data}` for this shape.  We reject it
    // with a typed FrameShape error rather than fabricating `caller: None`.
    if payload.len() != 2 {
        return Err(FprofError::FrameShape {
            frame_index,
            detail: format!(
                "call record missing {{cp, _}} annotation (got {}-element payload, expected 2; \
                 fprof always injects {{cp, _}} via match spec at fprof.erl:2125)",
                payload.len()
            ),
        });
    }
    let callee = parse_mfa_reducing_args(&payload[0]).ok_or_else(|| FprofError::FieldShape {
        frame_index,
        field: "call.MFA",
        detail: format!("{:?}", payload[0]),
    })?;
    let caller = parse_cp(&payload[1]).map_err(|detail| FprofError::FieldShape {
        frame_index,
        field: "call.cp",
        detail,
    })?;

    Ok(FprofEvent::Call {
        pid,
        callee,
        caller,
        timestamp,
    })
}

fn parse_single_mfa_or_undefined<F>(
    tag: &'static str,
    payload: &[Term],
    frame_index: usize,
    term: &Term,
    build: F,
) -> Result<FprofEvent, FprofError>
where
    F: FnOnce(Option<Mfa>) -> FprofEvent,
{
    if payload.len() != 1 {
        // Wrong payload length on a known tag is a structural error,
        // not a forward-compat unknown -- mirror parse_gc / parse_exit.
        return Err(FprofError::FrameShape {
            frame_index,
            detail: format!(
                "`{tag}` payload has {} elements, expected 1: {term:?}",
                payload.len()
            ),
        });
    }
    if matches!(&payload[0], Term::Atom(a) if a.as_str() == "undefined") {
        return Ok(build(None));
    }
    // Accept both arity form `{M, F, A}` and arg-list form
    // `{M, F, ArgList}`. fprof's `mfarity/1` (`fprof.erl:1402`)
    // collapses both at handler time; we mirror that by reducing
    // arg-list to arity here.
    parse_mfa_reducing_args(&payload[0])
        .map(|mfa| build(Some(mfa)))
        .ok_or_else(|| FprofError::FieldShape {
            frame_index,
            field: "return_to.MFA",
            detail: format!("{:?}", payload[0]),
        })
}

fn parse_single_mfa_or_zero<F>(
    tag: &'static str,
    payload: &[Term],
    frame_index: usize,
    term: &Term,
    build: F,
) -> Result<FprofEvent, FprofError>
where
    F: FnOnce(Option<Mfa>) -> FprofEvent,
{
    if payload.len() != 1 {
        // Wrong payload length on a known tag is a structural error,
        // not a forward-compat unknown -- mirror parse_gc / parse_exit.
        return Err(FprofError::FrameShape {
            frame_index,
            detail: format!(
                "`{tag}` payload has {} elements, expected 1: {term:?}",
                payload.len()
            ),
        });
    }
    // The sentinel is the integer value 0 independent of its ETF
    // representation (small, i32, or boxed BigInt).
    if erly_etf::term_to_i64(&payload[0]) == Some(0) {
        return Ok(build(None));
    }
    parse_mfa_reducing_args(&payload[0])
        .map(|mfa| build(Some(mfa)))
        .ok_or_else(|| FprofError::FieldShape {
            frame_index,
            field: "in_out.MFA",
            detail: format!("{:?}", payload[0]),
        })
}

fn parse_gc(
    pid: Pid,
    kind: GcKind,
    is_start: bool,
    payload: &[Term],
    timestamp: Timestamp,
    frame_index: usize,
) -> Result<FprofEvent, FprofError> {
    if payload.len() != 1 {
        return Err(FprofError::FrameShape {
            frame_index,
            detail: format!("gc payload has {} elements, expected 1", payload.len()),
        });
    }
    let info = payload[0].clone();
    Ok(if is_start {
        FprofEvent::GcStart {
            pid,
            kind,
            info,
            timestamp,
        }
    } else {
        FprofEvent::GcEnd {
            pid,
            kind,
            info,
            timestamp,
        }
    })
}

#[derive(Copy, Clone)]
enum SpawnDirection {
    /// `spawned`: the child process is the tracee, so the `pid` slot
    /// is the new process and `payload[0]` is the parent.
    ChildSide,
    /// `spawn`: the parent process is the tracee, so the `pid` slot
    /// is the parent and `payload[0]` is the new process.
    ParentSide,
}

fn parse_spawn(
    tracee_pid: Pid,
    payload: &[Term],
    timestamp: Timestamp,
    frame_index: usize,
    term: &Term,
    dir: SpawnDirection,
) -> Result<FprofEvent, FprofError> {
    if payload.len() != 2 {
        return Err(FprofError::FrameShape {
            frame_index,
            detail: format!(
                "spawn payload has {} elements, expected 2: {term:?}",
                payload.len()
            ),
        });
    }
    let other = match &payload[0] {
        Term::Pid(p) => p.clone(),
        _ => {
            return Err(FprofError::FieldShape {
                frame_index,
                field: "spawn.peer",
                detail: format!("{:?}", payload[0]),
            });
        }
    };
    let init = parse_mfa_or_args(&payload[1]).ok_or(FprofError::FieldShape {
        frame_index,
        field: "spawn.MFArgs",
        detail: format!("{:?}", payload[1]),
    })?;
    let (pid, parent) = match dir {
        SpawnDirection::ChildSide => (tracee_pid, other),
        SpawnDirection::ParentSide => (other, tracee_pid),
    };
    Ok(FprofEvent::Spawned {
        pid,
        parent,
        init,
        timestamp,
    })
}

fn parse_exception_from(
    pid: Pid,
    payload: &[Term],
    timestamp: Timestamp,
    frame_index: usize,
    term: &Term,
) -> Result<FprofEvent, FprofError> {
    // {trace_ts, Pid, exception_from, {M,F,A}, {Class, Value}, TS}
    // After stripping the outer trace_ts/Pid/tag and the trailing
    // timestamp, `payload` is [{M,F,A}, {Class, Value}].
    if payload.len() != 2 {
        return Err(FprofError::FrameShape {
            frame_index,
            detail: format!(
                "exception_from payload has {} elements, expected 2: {term:?}",
                payload.len()
            ),
        });
    }
    let mfa = parse_mfa(&payload[0]).ok_or_else(|| FprofError::FieldShape {
        frame_index,
        field: "exception_from.MFA",
        detail: format!("{:?}", payload[0]),
    })?;
    let (class, value) =
        parse_exception_class_val(&payload[1]).map_err(|detail| FprofError::FieldShape {
            frame_index,
            field: "exception_from.class_value",
            detail,
        })?;
    Ok(FprofEvent::ExceptionFrom {
        pid,
        mfa,
        class,
        value,
        timestamp,
    })
}

fn parse_exit(
    pid: Pid,
    payload: &[Term],
    timestamp: Timestamp,
    frame_index: usize,
    term: &Term,
) -> Result<FprofEvent, FprofError> {
    if payload.len() != 1 {
        return Err(FprofError::FrameShape {
            frame_index,
            detail: format!(
                "exit payload has {} elements, expected 1: {term:?}",
                payload.len()
            ),
        });
    }
    Ok(FprofEvent::Exit {
        pid,
        reason: payload[0].clone(),
        timestamp,
    })
}

// ---------------------------------------------------------------------
// Field decoders
// ---------------------------------------------------------------------

fn parse_mfa(term: &Term) -> Option<Mfa> {
    let els = match term {
        Term::Tuple(t) if t.len() == 3 => t,
        _ => return None,
    };
    let module = atom_of(&els[0])?;
    let function = atom_of(&els[1])?;
    let arity = term_to_u32(&els[2])?;
    Some(Mfa {
        module,
        function,
        arity,
    })
}

fn parse_mfa_or_args(term: &Term) -> Option<FprofMfaArgs> {
    let els = match term {
        Term::Tuple(t) if t.len() == 3 => t,
        _ => return None,
    };
    let module = atom_of(&els[0])?;
    let function = atom_of(&els[1])?;
    // The third element is either an integer arity or a list of args.
    if let Some(arity) = term_to_u32(&els[2]) {
        return Some(FprofMfaArgs::Arity(Mfa {
            module,
            function,
            arity,
        }));
    }
    // List form (proper list). ETF may represent long proper lists as chained
    // LIST_EXT terms in the tail, so flatten proper tails instead of accepting
    // only a single List with Nil tail.
    if let Some(elements) = proper_list_elements(&els[2]) {
        return Some(FprofMfaArgs::Args {
            module,
            function,
            args: elements,
        });
    }
    None
}

/// Parse an MFA while reducing an argument-list third element to its
/// arity without cloning the arguments. Call, return, in, and out
/// events retain only [`Mfa`]; spawned events use
/// [`parse_mfa_or_args`] because their public shape preserves values.
fn parse_mfa_reducing_args(term: &Term) -> Option<Mfa> {
    let els = match term {
        Term::Tuple(t) if t.len() == 3 => t,
        _ => return None,
    };
    let module = atom_of(&els[0])?;
    let function = atom_of(&els[1])?;
    let arity = term_to_u32(&els[2]).or_else(|| proper_list_len(&els[2]))?;
    Some(Mfa {
        module,
        function,
        arity,
    })
}

fn proper_list_len(term: &Term) -> Option<u32> {
    let mut len = 0_u32;
    let mut current = term;
    loop {
        match current {
            Term::Nil => return Some(len),
            Term::List { elements, tail } => {
                let segment_len = u32::try_from(elements.len()).ok()?;
                len = len.checked_add(segment_len)?;
                current = tail.as_ref();
            }
            _ => return None,
        }
    }
}

fn proper_list_elements(term: &Term) -> Option<Vec<Term>> {
    let mut out = Vec::new();
    let mut current = term;
    loop {
        match current {
            Term::Nil => return Some(out),
            Term::List { elements, tail } => {
                out.extend(elements.iter().cloned());
                current = tail.as_ref();
            }
            _ => return None,
        }
    }
}

/// `{Class, Value}` -> `(ExceptionClass, Term)`.
/// Mirrors `crate::events::parse_exception_class_val` but returns
/// a plain `String` error for embedding in `FprofError::FieldShape`.
fn parse_exception_class_val(term: &Term) -> Result<(ExceptionClass, Term), String> {
    match term {
        Term::Tuple(els) if els.len() == 2 => {
            let class = match &els[0] {
                Term::Atom(a) => match a.as_str() {
                    "error" => ExceptionClass::Error,
                    "exit" => ExceptionClass::Exit,
                    "throw" => ExceptionClass::Throw,
                    _ => ExceptionClass::Other(a.clone()),
                },
                _ => return Err(format!("exception class is not an atom: {:?}", els[0])),
            };
            Ok((class, els[1].clone()))
        }
        _ => Err(format!("expected {{Class, Value}} 2-tuple, got {term:?}")),
    }
}

/// `{cp, MFA | undefined}` -> `Option<Mfa>`.
fn parse_cp(term: &Term) -> Result<Option<Mfa>, String> {
    let els = match term {
        Term::Tuple(t) if t.len() == 2 => t,
        _ => return Err(format!("expected {{cp, _}}, got {term:?}")),
    };
    if !matches!(&els[0], Term::Atom(a) if a.as_str() == "cp") {
        return Err(format!("expected first element `cp`, got {:?}", els[0]));
    }
    if matches!(&els[1], Term::Atom(a) if a.as_str() == "undefined") {
        return Ok(None);
    }
    parse_mfa(&els[1])
        .map(Some)
        .ok_or_else(|| format!("expected MFA tuple, got {:?}", els[1]))
}

pub(crate) fn parse_timestamp(term: &Term, frame_index: usize) -> Result<Timestamp, FprofError> {
    if let Term::Tuple(els) = term
        && els.len() == 3
        && let Some(mega) = term_to_u32(&els[0])
        && let Some(sec) = term_to_u32(&els[1])
        && let Some(us) = term_to_u32(&els[2])
    {
        return Ok(Timestamp::NowStyle {
            mega_seconds: mega,
            seconds: sec,
            micro_seconds: us,
        });
    }
    // {MonotonicTime, UniqueInteger} -- strict_monotonic_timestamp flag.
    if let Term::Tuple(els) = term
        && els.len() == 2
    {
        let monotonic =
            term_to_i64_or_field_shape(&els[0], frame_index, "timestamp.strict_monotonic")?;
        let unique =
            term_to_i64_or_field_shape(&els[1], frame_index, "timestamp.strict_monotonic")?;
        return Ok(Timestamp::StrictMonotonic { monotonic, unique });
    }
    if let Some(n) = term_to_i64(term) {
        return Ok(Timestamp::Monotonic(n));
    }
    Err(FprofError::FieldShape {
        frame_index,
        field: "timestamp",
        detail: format!("{term:?}"),
    })
}

fn atom_of(term: &Term) -> Option<Atom> {
    match term {
        Term::Atom(a) => Some(a.clone()),
        _ => None,
    }
}

fn term_to_u32(term: &Term) -> Option<u32> {
    // Numeric conversion is erly-etf's job: term_to_i64 handles all
    // three integer variants (including padded BigInt encodings) with
    // the signed-range check; the u32 narrowing is checked here.
    erly_etf::term_to_i64(term).and_then(|v| u32::try_from(v).ok())
}

fn term_to_i64(term: &Term) -> Option<i64> {
    erly_etf::term_to_i64(term)
}

/// Decode `term` as an `i64`, or return a `FieldShape` error.
fn term_to_i64_or_field_shape(
    term: &Term,
    frame_index: usize,
    field: &'static str,
) -> Result<i64, FprofError> {
    term_to_i64(term).ok_or_else(|| FprofError::FieldShape {
        frame_index,
        field,
        detail: format!("{term:?}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::{BigInt, Sign};
    use erly_symbols::Atom;

    fn atom(s: &str) -> Term {
        Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn pid() -> Term {
        Term::Pid(erly_symbols::Pid::new(
            Atom::from_utf8(b"node@host").expect("valid atom"),
            42,
            0,
            1,
        ))
    }

    fn ts() -> Term {
        // {0, 1, 2}
        Term::Tuple(vec![
            Term::SmallInteger(0),
            Term::SmallInteger(1),
            Term::SmallInteger(2),
        ])
    }

    fn mfa(m: &str, f: &str, a: u32) -> Term {
        // Erlang arity is BEAM-bounded at 255 anyway, so a test
        // passing more than that is wrong about its intent.
        // Refuse to silently truncate.
        let arity_i32: i32 = a.try_into().expect("test mfa arity must fit in i32");
        Term::Tuple(vec![atom(m), atom(f), Term::Integer(arity_i32)])
    }

    #[test]
    fn decodes_call_with_cp_undefined() {
        // {trace_ts, Pid, call, {m,f,1}, {cp, undefined}, TS}
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("call"),
            mfa("m", "f", 1),
            Term::Tuple(vec![atom("cp"), atom("undefined")]),
            ts(),
        ]);
        let ev = parse_event(term, 0).unwrap();
        match ev {
            FprofEvent::Call { callee, caller, .. } => {
                assert_eq!(callee.module.as_str(), "m");
                assert_eq!(callee.function.as_str(), "f");
                assert_eq!(callee.arity, 1);
                assert!(caller.is_none());
            }
            other => panic!("expected Call, got {other:?}"),
        }
    }

    #[test]
    fn decodes_call_with_chained_arg_list() {
        let args = Term::List {
            elements: vec![atom("a"), atom("b")],
            tail: Box::new(Term::List {
                elements: vec![atom("c")],
                tail: Box::new(Term::Nil),
            }),
        };
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("call"),
            Term::Tuple(vec![atom("m"), atom("f"), args]),
            Term::Tuple(vec![atom("cp"), atom("undefined")]),
            ts(),
        ]);
        match parse_event(term, 0).unwrap() {
            FprofEvent::Call { callee, .. } => {
                assert_eq!(callee.module.as_str(), "m");
                assert_eq!(callee.function.as_str(), "f");
                assert_eq!(callee.arity, 3);
            }
            other => panic!("expected Call, got {other:?}"),
        }
    }

    #[test]
    fn decodes_call_with_cp_mfa() {
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("call"),
            mfa("a", "b", 0),
            Term::Tuple(vec![atom("cp"), mfa("c", "d", 2)]),
            ts(),
        ]);
        let ev = parse_event(term, 0).unwrap();
        match ev {
            FprofEvent::Call {
                caller: Some(cp), ..
            } => {
                assert_eq!(cp.module.as_str(), "c");
                assert_eq!(cp.function.as_str(), "d");
                assert_eq!(cp.arity, 2);
            }
            other => panic!("expected Call w/ caller, got {other:?}"),
        }
    }

    #[test]
    fn decodes_return_to_undefined() {
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("return_to"),
            atom("undefined"),
            ts(),
        ]);
        match parse_event(term, 0).unwrap() {
            FprofEvent::ReturnTo { target: None, .. } => {}
            other => panic!("expected ReturnTo undefined, got {other:?}"),
        }
    }

    #[test]
    fn decodes_in_zero() {
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("in"),
            Term::SmallInteger(0),
            ts(),
        ]);
        match parse_event(term, 0).unwrap() {
            FprofEvent::In { mfa: None, .. } => {}
            other => panic!("expected In(None), got {other:?}"),
        }
    }

    #[test]
    fn decodes_in_boxed_bigint_zero() {
        // The zero sentinel is the integer value 0 independent of its
        // ETF representation: a boxed BigInt zero lifts to In(None)
        // like the small-integer zero the ordinary producer emits.
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("in"),
            Term::BigInt(BigInt {
                sign: Sign::Positive,
                digits: vec![0],
            }),
            ts(),
        ]);
        match parse_event(term, 0).unwrap() {
            FprofEvent::In { mfa: None, .. } => {}
            other => panic!("expected In(None) for BigInt zero, got {other:?}"),
        }
    }

    #[test]
    fn timestamp_components_accept_padded_bigint_terms() {
        // ETF BigInt encodings may carry redundant trailing zero bytes
        // (magnitude 1 in nine digits); erly-etf::term_to_i64 trims
        // them, so a padded boxed 1 decodes as a u32 timestamp
        // component rather than failing the frame.
        let padded_one = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![1, 0, 0, 0, 0, 0, 0, 0, 0],
        });
        let term = Term::Tuple(vec![
            padded_one,
            Term::SmallInteger(0),
            Term::SmallInteger(0),
        ]);
        match parse_timestamp(&term, 3).expect("padded BigInt 1 fits every u32 domain") {
            Timestamp::NowStyle { mega_seconds, .. } => assert_eq!(mega_seconds, 1),
            other => panic!("expected NowStyle, got {other:?}"),
        }
    }

    #[test]
    fn decodes_out_with_mfa() {
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("out"),
            mfa("m", "f", 0),
            ts(),
        ]);
        match parse_event(term, 0).unwrap() {
            FprofEvent::Out { mfa: Some(m), .. } => assert_eq!(m.function.as_str(), "f"),
            other => panic!("expected Out, got {other:?}"),
        }
    }

    #[test]
    fn return_to_empty_payload_is_frame_shape() {
        // {trace_ts, Pid, return_to, TS} -- payload length 0 on a
        // known tag is a structural error, not a forward-compat
        // Unknown (mirrors parse_gc / parse_exit, which return
        // FrameShape for the wrong payload length).
        let term = Term::Tuple(vec![atom("trace_ts"), pid(), atom("return_to"), ts()]);
        match parse_event(term, 0) {
            Err(FprofError::FrameShape { .. }) => {}
            other => panic!("expected FrameShape, got {other:?}"),
        }
    }

    #[test]
    fn in_empty_payload_is_frame_shape() {
        let term = Term::Tuple(vec![atom("trace_ts"), pid(), atom("in"), ts()]);
        match parse_event(term, 0) {
            Err(FprofError::FrameShape { .. }) => {}
            other => panic!("expected FrameShape, got {other:?}"),
        }
    }

    #[test]
    fn out_empty_payload_is_frame_shape() {
        let term = Term::Tuple(vec![atom("trace_ts"), pid(), atom("out"), ts()]);
        match parse_event(term, 0) {
            Err(FprofError::FrameShape { .. }) => {}
            other => panic!("expected FrameShape, got {other:?}"),
        }
    }

    #[test]
    fn decodes_gc_minor() {
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("gc_minor_start"),
            Term::Nil,
            ts(),
        ]);
        match parse_event(term, 0).unwrap() {
            FprofEvent::GcStart {
                kind: GcKind::Minor,
                ..
            } => {}
            other => panic!("expected GcStart Minor, got {other:?}"),
        }
    }

    #[test]
    fn decodes_gc_major_end() {
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("gc_major_end"),
            Term::Nil,
            ts(),
        ]);
        match parse_event(term, 0).unwrap() {
            FprofEvent::GcEnd {
                kind: GcKind::Major,
                ..
            } => {}
            other => panic!("expected GcEnd Major, got {other:?}"),
        }
    }

    #[test]
    fn decodes_gc_unspecified() {
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("gc_start"),
            Term::Nil,
            ts(),
        ]);
        match parse_event(term, 0).unwrap() {
            FprofEvent::GcStart {
                kind: GcKind::Unspecified,
                ..
            } => {}
            other => panic!("expected GcStart Unspecified, got {other:?}"),
        }
    }

    #[test]
    fn decodes_spawned_otp19() {
        // {trace_ts, NewPid, spawned, ParentPid, {m,f,2}, TS}
        let parent = Term::Pid(erly_symbols::Pid::new(
            Atom::from_utf8(b"node@host").expect("valid atom"),
            100,
            0,
            1,
        ));
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("spawned"),
            parent,
            mfa("m", "f", 2),
            ts(),
        ]);
        match parse_event(term, 0).unwrap() {
            FprofEvent::Spawned {
                pid,
                parent,
                init: FprofMfaArgs::Arity(m),
                ..
            } => {
                assert_eq!(pid.id(), 42);
                assert_eq!(parent.id(), 100);
                assert_eq!(m.function.as_str(), "f");
            }
            other => panic!("expected Spawned, got {other:?}"),
        }
    }

    #[test]
    fn decodes_spawned_with_chained_arg_list() {
        let parent = Term::Pid(erly_symbols::Pid::new(
            Atom::from_utf8(b"node@host").expect("valid atom"),
            100,
            0,
            1,
        ));
        let args = Term::List {
            elements: vec![atom("a"), atom("b")],
            tail: Box::new(Term::List {
                elements: vec![atom("c")],
                tail: Box::new(Term::Nil),
            }),
        };
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("spawned"),
            parent,
            Term::Tuple(vec![atom("m"), atom("f"), args]),
            ts(),
        ]);

        match parse_event(term, 0).unwrap() {
            FprofEvent::Spawned {
                init:
                    FprofMfaArgs::Args {
                        module,
                        function,
                        args,
                    },
                ..
            } => {
                assert_eq!(module.as_str(), "m");
                assert_eq!(function.as_str(), "f");
                assert_eq!(args, vec![atom("a"), atom("b"), atom("c")]);
            }
            other => panic!("expected Spawned with args, got {other:?}"),
        }
    }

    #[test]
    fn decodes_spawn_pre_otp19_swaps_pid_and_child() {
        // pre-19: {trace_ts, ParentPid, spawn, ChildPid, MFArgs, TS}
        // Our typed shape: pid = Child, parent = Parent.
        let child = Term::Pid(erly_symbols::Pid::new(
            Atom::from_utf8(b"node@host").expect("valid atom"),
            500,
            0,
            1,
        ));
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(), // parent (id=42)
            atom("spawn"),
            child,
            mfa("m", "f", 0),
            ts(),
        ]);
        match parse_event(term, 0).unwrap() {
            FprofEvent::Spawned { pid, parent, .. } => {
                assert_eq!(pid.id(), 500);
                assert_eq!(parent.id(), 42);
            }
            other => panic!("expected Spawned, got {other:?}"),
        }
    }

    #[test]
    fn decodes_exit() {
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("exit"),
            atom("normal"),
            ts(),
        ]);
        match parse_event(term, 0).unwrap() {
            FprofEvent::Exit { reason, .. } => match &reason {
                Term::Atom(a) => assert_eq!(a.as_str(), "normal"),
                other => panic!("expected atom reason, got {other:?}"),
            },
            other => panic!("expected Exit, got {other:?}"),
        }
    }

    #[test]
    fn decodes_drop_term() {
        let term = Term::Tuple(vec![atom("drop"), Term::SmallInteger(42)]);
        match parse_event(term, 0).unwrap() {
            FprofEvent::Drop { dropped: 42 } => {}
            other => panic!("expected Drop(42), got {other:?}"),
        }
    }

    #[test]
    fn unknown_tag_surfaces_unknown_variant() {
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("send"),
            atom("msg"),
            ts(),
        ]);
        match parse_event(term, 0).unwrap() {
            FprofEvent::Unknown { .. } => {}
            other => panic!("expected Unknown, got {other:?}"),
        }
    }

    #[test]
    fn unknown_tag_moves_original_term() {
        let bytes = vec![7; 4096];
        let original_ptr = bytes.as_ptr();
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("send"),
            Term::Binary(bytes),
            ts(),
        ]);

        let event = parse_event(term, 0).unwrap();
        match &event {
            FprofEvent::Unknown {
                term: Term::Tuple(elements),
            } => match &elements[3] {
                Term::Binary(bytes) => assert_eq!(bytes.as_ptr(), original_ptr),
                other => panic!("expected binary payload, got {other:?}"),
            },
            other => panic!("expected Unknown, got {other:?}"),
        }
    }

    #[test]
    fn non_pid_trace_moves_original_term() {
        let bytes = vec![7; 4096];
        let original_ptr = bytes.as_ptr();
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            Term::Binary(bytes),
            atom("call"),
            mfa("m", "f", 0),
            Term::Tuple(vec![atom("cp"), atom("undefined")]),
            ts(),
        ]);

        let event = parse_event(term, 0).unwrap();
        match &event {
            FprofEvent::Unknown {
                term: Term::Tuple(elements),
            } => match &elements[1] {
                Term::Binary(bytes) => assert_eq!(bytes.as_ptr(), original_ptr),
                other => panic!("expected binary pid slot, got {other:?}"),
            },
            other => panic!("expected Unknown, got {other:?}"),
        }
    }

    #[test]
    fn decodes_exception_from_throw() {
        // {trace_ts, Pid, exception_from, {m,f,1}, {throw, oops}, TS}
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("exception_from"),
            mfa("m", "f", 1),
            Term::Tuple(vec![atom("throw"), atom("oops")]),
            ts(),
        ]);
        let ev = parse_event(term, 0).unwrap();
        match ev {
            FprofEvent::ExceptionFrom {
                mfa,
                class: crate::events::ExceptionClass::Throw,
                ..
            } => {
                assert_eq!(mfa.module.as_str(), "m");
                assert_eq!(mfa.function.as_str(), "f");
                assert_eq!(mfa.arity, 1);
            }
            other => panic!("expected ExceptionFrom(Throw), got {other:?}"),
        }
    }

    #[test]
    fn decodes_exception_from_error() {
        // {trace_ts, Pid, exception_from, {m,f,0}, {error, badarg}, TS}
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("exception_from"),
            mfa("m", "f", 0),
            Term::Tuple(vec![atom("error"), atom("badarg")]),
            ts(),
        ]);
        match parse_event(term, 0).unwrap() {
            FprofEvent::ExceptionFrom {
                class: crate::events::ExceptionClass::Error,
                ..
            } => {}
            other => panic!("expected ExceptionFrom(Error), got {other:?}"),
        }
    }

    #[test]
    fn exception_from_bad_class_value_errors() {
        // {Class, Value} slot has wrong shape (not a 2-tuple)
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("exception_from"),
            mfa("m", "f", 1),
            atom("not_a_tuple"),
            ts(),
        ]);
        let err = parse_event(term, 3).unwrap_err();
        assert!(matches!(
            err,
            FprofError::FieldShape {
                field: "exception_from.class_value",
                ..
            }
        ));
    }

    #[test]
    fn empty_tuple_errors() {
        let term = Term::Tuple(vec![]);
        let err = parse_event(term, 7).unwrap_err();
        match err {
            FprofError::FrameShape { frame_index: 7, .. } => {}
            other => panic!("expected FrameShape, got {other:?}"),
        }
    }

    #[test]
    fn non_atom_tag_errors() {
        let term = Term::Tuple(vec![Term::SmallInteger(0)]);
        let err = parse_event(term, 0).unwrap_err();
        assert!(matches!(err, FprofError::FrameShape { .. }));
    }

    #[test]
    fn non_tuple_term_surfaces_unknown() {
        let term = Term::SmallInteger(5);
        match parse_event(term, 0).unwrap() {
            FprofEvent::Unknown { .. } => {}
            other => panic!("expected Unknown, got {other:?}"),
        }
    }

    #[test]
    fn call_with_unrecognised_cp_errors() {
        // {cp, ...} field has wrong shape (not undefined, not MFA)
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("call"),
            mfa("m", "f", 1),
            Term::Tuple(vec![atom("cp"), Term::SmallInteger(0)]),
            ts(),
        ]);
        let err = parse_event(term, 0).unwrap_err();
        assert!(matches!(
            err,
            FprofError::FieldShape {
                field: "call.cp",
                ..
            }
        ));
    }

    #[test]
    fn decodes_strict_monotonic_timestamp() {
        // {MonotonicTime, UniqueInteger} -- strict_monotonic_timestamp flag
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("exit"),
            atom("normal"),
            Term::Tuple(vec![Term::Integer(-1234), Term::SmallInteger(99)]),
        ]);
        match parse_event(term, 0).unwrap() {
            FprofEvent::Exit { timestamp, .. } => match timestamp {
                Timestamp::StrictMonotonic { monotonic, unique } => {
                    assert_eq!(monotonic, -1234);
                    assert_eq!(unique, 99);
                }
                other => panic!("expected StrictMonotonic, got {other:?}"),
            },
            other => panic!("expected Exit, got {other:?}"),
        }
    }

    // ---------------------------------------------------------------
    // Known-tag wrong-arity payloads must fail-fast with FrameShape,
    // not silently surface as FprofEvent::Unknown. The `Unknown`
    // variant is reserved for unknown *tag atoms* (atoms outside our
    // enumeration); a known tag carrying a malformed payload is
    // malformed input, not a forward-compat hatch. Aligned across
    // parse_gc / parse_exit / parse_spawn / parse_exception_from
    // (see fprof.erl:2345-2547).
    // ---------------------------------------------------------------

    #[test]
    fn exit_wrong_arity_zero_errors() {
        // {trace_ts, Pid, exit, TS} -- payload empty.
        let term = Term::Tuple(vec![atom("trace_ts"), pid(), atom("exit"), ts()]);
        let err = parse_event(term, 3).unwrap_err();
        match err {
            FprofError::FrameShape {
                frame_index: 3,
                detail,
            } => assert!(
                detail.starts_with("exit payload has 0 elements"),
                "got detail: {detail}"
            ),
            other => panic!("expected FrameShape, got {other:?}"),
        }
    }

    #[test]
    fn exit_wrong_arity_two_errors() {
        // {trace_ts, Pid, exit, normal, extra, TS} -- payload has 2.
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("exit"),
            atom("normal"),
            atom("extra"),
            ts(),
        ]);
        let err = parse_event(term, 9).unwrap_err();
        match err {
            FprofError::FrameShape {
                frame_index: 9,
                detail,
            } => assert!(
                detail.starts_with("exit payload has 2 elements"),
                "got detail: {detail}"
            ),
            other => panic!("expected FrameShape, got {other:?}"),
        }
    }

    #[test]
    fn spawn_wrong_arity_zero_errors() {
        // {trace_ts, Pid, spawned, TS} -- payload empty.
        let term = Term::Tuple(vec![atom("trace_ts"), pid(), atom("spawned"), ts()]);
        let err = parse_event(term, 1).unwrap_err();
        match err {
            FprofError::FrameShape {
                frame_index: 1,
                detail,
            } => assert!(
                detail.starts_with("spawn payload has 0 elements"),
                "got detail: {detail}"
            ),
            other => panic!("expected FrameShape, got {other:?}"),
        }
    }

    #[test]
    fn spawn_wrong_arity_three_errors() {
        // payload has 3 instead of 2: {Parent, MFArgs, extra}.
        let parent = Term::Pid(erly_symbols::Pid::new(
            Atom::from_utf8(b"node@host").expect("valid atom"),
            7,
            0,
            1,
        ));
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("spawned"),
            parent,
            mfa("m", "f", 0),
            atom("extra"),
            ts(),
        ]);
        let err = parse_event(term, 2).unwrap_err();
        match err {
            FprofError::FrameShape {
                frame_index: 2,
                detail,
            } => assert!(
                detail.starts_with("spawn payload has 3 elements"),
                "got detail: {detail}"
            ),
            other => panic!("expected FrameShape, got {other:?}"),
        }
    }

    #[test]
    fn exception_from_wrong_arity_one_errors() {
        // payload has 1 instead of 2: missing {Class, Value}.
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("exception_from"),
            mfa("m", "f", 1),
            ts(),
        ]);
        let err = parse_event(term, 4).unwrap_err();
        match err {
            FprofError::FrameShape {
                frame_index: 4,
                detail,
            } => assert!(
                detail.starts_with("exception_from payload has 1 elements"),
                "got detail: {detail}"
            ),
            other => panic!("expected FrameShape, got {other:?}"),
        }
    }

    #[test]
    fn exception_from_wrong_arity_three_errors() {
        // payload has 3 instead of 2.
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("exception_from"),
            mfa("m", "f", 0),
            Term::Tuple(vec![atom("error"), atom("badarg")]),
            atom("extra"),
            ts(),
        ]);
        let err = parse_event(term, 6).unwrap_err();
        match err {
            FprofError::FrameShape {
                frame_index: 6,
                detail,
            } => assert!(
                detail.starts_with("exception_from payload has 3 elements"),
                "got detail: {detail}"
            ),
            other => panic!("expected FrameShape, got {other:?}"),
        }
    }

    #[test]
    fn unknown_timestamp_shape_errors() {
        // A 4-tuple is not a valid timestamp shape.
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("exit"),
            atom("normal"),
            Term::Tuple(vec![
                Term::SmallInteger(0),
                Term::SmallInteger(1),
                Term::SmallInteger(2),
                Term::SmallInteger(3),
            ]),
        ]);
        let err = parse_event(term, 5).unwrap_err();
        assert!(matches!(
            err,
            FprofError::FieldShape {
                field: "timestamp",
                frame_index: 5,
                ..
            }
        ));
    }

    // ---------------------------------------------------------------
    // A 5-element call record (no {cp, _} annotation)
    // rejects with FrameShape.
    //
    // {trace_ts, Pid, call, MFA, TS} -- the 5-element shape produced
    // by erlang:trace_pattern with {exception_trace} -- is rejected by
    // OTP's fprof.erl:2345-2350 ({incorrect_trace_data}). We surface
    // FprofError::FrameShape for the same shape.
    // ---------------------------------------------------------------

    #[test]
    fn call_without_cp_annotation_rejects_with_frame_shape() {
        // {trace_ts, Pid, call, {m,f,1}, TS} -- 5-element, no {cp, _}.
        let term = Term::Tuple(vec![
            atom("trace_ts"),
            pid(),
            atom("call"),
            mfa("m", "f", 1),
            ts(),
        ]);
        let err = parse_event(term, 7).unwrap_err();
        match err {
            FprofError::FrameShape {
                frame_index: 7,
                ref detail,
            } => {
                assert!(
                    detail.contains("missing {cp, _}"),
                    "detail should mention missing {{cp, _}}: {detail}"
                );
            }
            other => panic!("expected FrameShape, got {other:?}"),
        }
    }

    // ---------------------------------------------------------------
    // A plain {trace, ...} tuple (no _ts) rejects with
    // FrameShape.
    //
    // fprof.erl::trace_flags (lines 2140-2148) always sets the
    // timestamp flag; bare {trace, ...} tuples are not produced by
    // fprof. We surface FprofError::FrameShape rather than fabricating
    // a zero timestamp.
    // ---------------------------------------------------------------

    #[test]
    fn plain_trace_without_ts_rejects_with_frame_shape() {
        // {trace, Pid, call, {m,f,1}, {cp, undefined}} -- 5-element, no _ts.
        let term = Term::Tuple(vec![
            atom("trace"),
            pid(),
            atom("call"),
            mfa("m", "f", 1),
            Term::Tuple(vec![atom("cp"), atom("undefined")]),
        ]);
        let err = parse_event(term, 3).unwrap_err();
        match err {
            FprofError::FrameShape {
                frame_index: 3,
                ref detail,
            } => {
                assert!(
                    detail.contains("lacks _ts suffix"),
                    "detail should mention missing _ts suffix: {detail}"
                );
            }
            other => panic!("expected FrameShape, got {other:?}"),
        }
    }

    #[test]
    fn plain_trace_out_without_ts_rejects_with_frame_shape() {
        // {trace, Pid, out, {m,f,0}} -- 4-element, no _ts.
        let term = Term::Tuple(vec![atom("trace"), pid(), atom("out"), mfa("m", "f", 0)]);
        let err = parse_event(term, 0).unwrap_err();
        assert!(
            matches!(err, FprofError::FrameShape { .. }),
            "expected FrameShape, got {err:?}"
        );
    }

    #[test]
    fn bigint_i64_conversion_handles_signed_lower_endpoint() {
        // Numeric conversion delegates to erly-etf; pin through the
        // term path that the magnitude-2^63 lower endpoint round-trips
        // instead of overflowing on negate.
        let min = Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![0, 0, 0, 0, 0, 0, 0, 0x80], // LE 2^63
        });
        assert_eq!(term_to_i64(&min), Some(i64::MIN));
        // One step larger in magnitude is out of range.
        let over = Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![0, 0, 0, 0, 0, 0, 0, 0x81],
        });
        assert_eq!(term_to_i64(&over), None);
        // Just inside stays representable through the negation path.
        let inside = Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F], // -(2^63 - 1)
        });
        assert_eq!(term_to_i64(&inside), Some(i64::MIN + 1));
    }

    #[test]
    fn timestamp_components_accept_fitting_bigint_terms() {
        // erly-etf's Integer is i32, so a timestamp component in
        // (i32::MAX, u32::MAX] can only arrive boxed. A {Mega, Sec, Us}
        // tuple carrying such a component is inside the u32 domains
        // and must decode as a NowStyle timestamp rather than falling
        // through to FieldShape.
        let u32_max = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0xFF, 0xFF, 0xFF, 0xFF], // u32::MAX
        });
        let term = Term::Tuple(vec![Term::SmallInteger(0), u32_max, Term::SmallInteger(0)]);
        match parse_timestamp(&term, 3).expect("u32::MAX seconds fit the u32 component domain") {
            Timestamp::NowStyle { seconds, .. } => assert_eq!(seconds, u32::MAX),
            other => panic!("expected NowStyle, got {other:?}"),
        }

        // Beyond u32::MAX stays out of range: the tuple falls through
        // to the typed FieldShape error instead of truncating.
        let over = Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0, 0, 0, 0, 1], // 2^32
        });
        let term = Term::Tuple(vec![Term::SmallInteger(0), over, Term::SmallInteger(0)]);
        assert!(
            matches!(
                parse_timestamp(&term, 3),
                Err(FprofError::FieldShape { .. })
            ),
            "seconds above u32::MAX must not truncate"
        );
    }
}
