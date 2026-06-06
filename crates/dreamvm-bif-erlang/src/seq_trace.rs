//! `erlang:seq_trace/2`, `seq_trace_print/{1,2}`, `seq_trace_info/1` BIFs.
//!
//! BEAM's sequential-trace (seq_trace) facility tags messages with a per-
//! process token; tagged messages cause trace events to fire on send,
//! receive, and print. Subsystems like `dbg` and OTP system-event capture
//! depend on the API surface being defined.
//!
//! DREAM stores the token on `ProcessFlags::seq_trace_token`. Propagation
//! across send/receive is not yet wired -- the token is per-process state
//! only at v0.6. `seq_trace_info/1` reads back the stored values
//! BEAM-faithfully, and `seq_trace_print/{1,2}` returns `false` when no
//! token is set (matching OTP's behaviour for an inactive print flag).
//!
//! OTP source:
//! - `erts/preloaded/src/erlang.erl::seq_trace/2`, `seq_trace_print/1,2`,
//!   `seq_trace_info/1` (exports + specs around lines 502 / 6042 / 8784).
//! - `erts/emulator/beam/bif.c::seq_trace_2` + `seq_trace_info_1`.

use dreamvm_error::Exception;
use dreamvm_process::{ProcessTable, SeqTraceToken};
use dreamvm_term::{Pid, Repr, Term};
use erly_symbols::Atom;

use dreamvm_bif_macro::bif;

fn atom(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

fn nil() -> Term {
    Term(Repr::Nil)
}

fn bool_term(b: bool) -> Term {
    atom(if b { "true" } else { "false" })
}

/// Read `b` from a Term: accepts the atoms `true` / `false`. Returns None
/// on non-boolean input.
fn term_to_bool(t: &Term) -> Option<bool> {
    match &t.0 {
        Repr::Atom(a) => match a.atom().as_str() {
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
    match &t.0 {
        Repr::Int(n) => *n,
        _ => 0,
    }
}

/// Encode a `serial` value as `{Prev, Curr}` tuple.
fn serial_tuple(prev: i64, curr: i64) -> Term {
    Term(Repr::Tuple(vec![
        Term(Repr::Int(prev)),
        Term(Repr::Int(curr)),
    ]))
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
    let comp_str = match &component.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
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
                Term(Repr::Int(token.label))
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
            match &value.0 {
                Repr::Tuple(elems) if elems.len() == 2 => {
                    if let (Repr::Int(p), Repr::Int(c)) = (&elems[0].0, &elems[1].0) {
                        token.serial_prev = *p;
                        token.serial_curr = *c;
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
    let what_str = match &what.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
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
        "label" => Term(Repr::Int(token.label)),
        "serial" => serial_tuple(token.serial_prev, token.serial_curr),
        "send" => bool_term(token.send),
        "receive" => bool_term(token.recv),
        "print" => bool_term(token.print),
        "timestamp" => bool_term(token.timestamp),
        "monotonic_timestamp" => bool_term(token.monotonic_timestamp),
        "strict_monotonic_timestamp" => bool_term(token.strict_monotonic_timestamp),
        _ => return Err(Exception::badarg_no_interner()),
    };

    Ok(Term(Repr::Tuple(vec![what, value])))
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
    let label_val = match &label.0 {
        Repr::Int(n) => *n,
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
        assert!(matches!(res.0, Repr::Nil));
    }

    #[test]
    fn seq_trace_set_label_then_read_back() {
        let (mut table, pid) = setup();
        let caller = Pid::new(pid);
        let prev =
            bif_seq_trace_2_inner(&caller, atom("label"), Term(Repr::Int(42)), &mut table).unwrap();
        // Previously no token, so [] is returned.
        assert!(matches!(prev.0, Repr::Nil));
        let info = bif_seq_trace_info_1_inner(&caller, atom("label"), &mut table).unwrap();
        match &info.0 {
            Repr::Tuple(elems) => {
                assert_eq!(elems.len(), 2);
                assert!(matches!(&elems[1].0, Repr::Int(42)));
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
        assert!(matches!(&fires.0, Repr::Atom(a) if a.atom().as_str() == "false"));
        bif_seq_trace_2_inner(&caller, atom("print"), atom("true"), &mut table).unwrap();
        let fires = bif_seq_trace_print_1_inner(&caller, atom("anything"), &mut table).unwrap();
        assert!(matches!(&fires.0, Repr::Atom(a) if a.atom().as_str() == "true"));
    }

    #[test]
    fn seq_trace_serial_round_trip() {
        let (mut table, pid) = setup();
        let caller = Pid::new(pid);
        let serial = serial_tuple(0, 7);
        bif_seq_trace_2_inner(&caller, atom("serial"), serial, &mut table).unwrap();
        let info = bif_seq_trace_info_1_inner(&caller, atom("serial"), &mut table).unwrap();
        match &info.0 {
            Repr::Tuple(outer) => {
                assert_eq!(outer.len(), 2);
                match &outer[1].0 {
                    Repr::Tuple(inner) => {
                        assert_eq!(inner.len(), 2);
                        assert!(matches!(&inner[0].0, Repr::Int(0)));
                        assert!(matches!(&inner[1].0, Repr::Int(7)));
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
        bif_seq_trace_2_inner(&caller, atom("label"), Term(Repr::Int(7)), &mut table).unwrap();
        bif_seq_trace_2_inner(&caller, atom("print"), atom("true"), &mut table).unwrap();
        // Mismatched label -> false.
        let res =
            bif_seq_trace_print_2_inner(&caller, Term(Repr::Int(99)), nil(), &mut table).unwrap();
        assert!(matches!(&res.0, Repr::Atom(a) if a.atom().as_str() == "false"));
        // Matching label -> true.
        let res =
            bif_seq_trace_print_2_inner(&caller, Term(Repr::Int(7)), nil(), &mut table).unwrap();
        assert!(matches!(&res.0, Repr::Atom(a) if a.atom().as_str() == "true"));
    }
}
