//! `erlang:match_spec_test/3` -- validate and run a match specification.
//!
//! OTP `match_spec_test(MatchAgainst, MatchSpec, Type)` tests a match
//! specification (as used by `ets:select/2` and `trace:function/4`) for
//! syntactic correctness AND runs it against a candidate object. Two dialects:
//!
//! - `Type = table`: `MatchAgainst` is a tuple/term. Returns
//!   `{ok, Result, [], Warnings}` where `Result` is the match-spec body's
//!   output, or the atom `false` if no clause matches.
//! - `Type = trace`: `MatchAgainst` is the call argument list. Returns
//!   `{ok, Result, Flags, Warnings}` where `Result` is `true` (emit, no
//!   message append), `false` (suppress), or the appended message term; and
//!   `Flags` is `[return_trace]` when the body requested it.
//!
//! A malformed spec returns `{error, [{error, Reason}]}` for either dialect.
//!
//! This backs `dbg:lint_tp/1` (trace-pattern validation, used pervasively by
//! the trace/debug tooling and by `et_collector` when `trace_global` is set),
//! and `ets:test_ms/2`. Before this arm existed the BIF was an unimplemented
//! `nif_error` stub returning `{error, undefined}`, which crashed every caller
//! that validated a trace pattern (e.g. `et_collector:start_link([{trace_global,
//! true}, ...])`).
//!
//! DREAM reuses the `dreamvm-ets` match-spec engine -- the same engine that
//! backs ETS `select` and live tracing -- exactly as OTP shares
//! `db_prog_match` between ETS and tracing (`erl_db_util.c`).
//!
//! OTP source: `erts/emulator/beam/erl_db_util.c::db_match_spec_test`
//! (the `match_spec_test_3` BIF body) and `erlang.erl::match_spec_test/3`.

use dreamvm_error::Exception;
use dreamvm_ets::{MatchEnv, compile_match_spec, compile_trace_match_spec};
use dreamvm_term::{ReprView, Term};

/// Intern a small ASCII atom name into a `Term`. Panics only on a malformed
/// UTF-8 literal, which cannot occur for the fixed `&'static str` callers here.
fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("atom"))
}

/// Build the `{error, [{error, ReasonCharlist}]}` value OTP returns for a
/// malformed match spec. The natural-language reason string is DREAM's
/// compiler diagnostic; the SHAPE (`{error, [{error, string()}]}`) is the
/// OTP contract that `dbg:lint_tp` and `ets:test_ms` key off.
fn compile_error(reason: &str) -> Term {
    let charlist = charlist_from_str(reason);
    let inner = Term::tuple(vec![atom("error"), charlist]);
    Term::tuple(vec![atom("error"), Term::cons(inner, Term::nil())])
}

/// Build a charlist (proper list of code points) from a Rust `&str`.
fn charlist_from_str(s: &str) -> Term {
    let mut acc = Term::nil();
    for ch in s.chars().rev() {
        acc = Term::cons(Term::from(ch as i64), acc);
    }
    acc
}

/// Dispatch `erlang:match_spec_test/3`. Returns `None` for an unrecognised
/// `Type` atom so the caller raises `badarg` (OTP raises `badarg` for any
/// `Type` other than `table` / `trace`).
pub(crate) fn dispatch_match_spec_test(args: &[Term]) -> Option<Result<Term, Exception>> {
    let object = &args[0];
    let spec = &args[1];
    let type_atom = match args[2].view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        // Non-atom Type -> badarg (OTP).
        _ => return Some(Err(Exception::badarg_no_interner())),
    };

    match type_atom.as_str() {
        "table" => Some(Ok(run_table(object, spec))),
        "trace" => Some(Ok(run_trace(object, spec))),
        // Unknown Type -> badarg (OTP `db_match_spec_test` rejects it).
        _ => Some(Err(Exception::badarg_no_interner())),
    }
}

/// `Type = table`: `{ok, Result, [], []}` where `Result` is the body output
/// or the atom `false` if no clause matched. The match runs detached (no
/// caller pid); `self/0` / `node/0` guards therefore fail, matching the fact
/// that `match_spec_test` is a validation utility with no associated trace
/// target.
fn run_table(object: &Term, spec: &Term) -> Term {
    match compile_match_spec(spec) {
        Err(reason) => compile_error(&reason),
        Ok(compiled) => {
            let result = compiled.run(object).unwrap_or_else(|| atom("false"));
            ok_tuple(result, Term::nil())
        }
    }
}

/// `Type = trace`: `{ok, Result, Flags, []}`.
///   - no clause matched / body `false` -> `Result = false`, `Flags = []`
///   - body `true` (emit, no append) -> `Result = true`
///   - body returns a message term -> `Result = that term`
///   - `Flags = [return_trace]` when `{return_trace}` / `{exception_trace}`
///     was seen in the body.
fn run_trace(object: &Term, spec: &Term) -> Term {
    match compile_trace_match_spec(spec) {
        Err(reason) => compile_error(&reason),
        Ok(compiled) => {
            let res = compiled.run_trace(object, &MatchEnv::detached());
            let result = if !res.should_emit() {
                atom("false")
            } else {
                // appended_message() is None when the body returned `true`
                // (emit unchanged); otherwise it is the message term.
                res.appended_message().unwrap_or_else(|| atom("true"))
            };
            let flags = if res.actions.return_trace || res.actions.exception_trace {
                Term::cons(atom("return_trace"), Term::nil())
            } else {
                Term::nil()
            };
            ok_tuple(result, flags)
        }
    }
}

/// `{ok, Result, Flags, Warnings}`. DREAM's compiler surfaces hard errors via
/// `compile_error`; it has no warning channel, so `Warnings` is always `[]`
/// (OTP likewise returns `[]` for well-formed specs without deprecated forms).
fn ok_tuple(result: Term, flags: Term) -> Term {
    Term::tuple(vec![atom("ok"), result, flags, Term::nil()])
}

#[cfg(test)]
mod tests {
    use super::{atom as atom_str, dispatch_match_spec_test};
    use dreamvm_term::{ReprView, Term};

    /// Build `[{Head, Guards, Body}]` -- a one-clause match spec.
    fn spec(head: Term, guards: Term, body: Term) -> Term {
        let clause = Term::tuple(vec![head, guards, body]);
        Term::cons(clause, Term::nil())
    }

    fn list(elems: Vec<Term>) -> Term {
        let mut acc = Term::nil();
        for e in elems.into_iter().rev() {
            acc = Term::cons(e, acc);
        }
        acc
    }

    /// Run the BIF and unwrap to a Term (asserts no exception).
    fn run(object: Term, ms: Term, ty: &str) -> Term {
        dispatch_match_spec_test(&[object, ms, atom_str(ty)])
            .expect("dispatch returns Some")
            .expect("no exception")
    }

    fn as_tuple(t: &Term) -> Vec<Term> {
        match t.view() {
            ReprView::Tuple(e) => e.to_vec(),
            other => panic!("expected tuple, got {other:?}"),
        }
    }

    fn atom_eq(t: &Term, name: &str) -> bool {
        matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == name)
    }

    #[test]
    fn unknown_type_raises_badarg() {
        let r = dispatch_match_spec_test(&[Term::nil(), Term::nil(), atom_str("bogus")])
            .expect("dispatch returns Some");
        assert!(r.is_err(), "unknown Type must raise badarg");
    }

    #[test]
    fn table_match_returns_ok_result_empty_flags() {
        // OTP: match_spec_test([a,b], [{['$1','$2'],[],['$1']}], table)
        //        = {ok, a, [], []}.
        let ms = spec(
            list(vec![atom_str("$1"), atom_str("$2")]),
            Term::nil(),
            list(vec![atom_str("$1")]),
        );
        let object = list(vec![atom_str("a"), atom_str("b")]);
        let t = run(object, ms, "table");
        let e = as_tuple(&t);
        assert_eq!(e.len(), 4, "table result must be a 4-tuple");
        assert!(atom_eq(&e[0], "ok"), "tag must be ok");
        assert!(atom_eq(&e[1], "a"), "result must be the bound a");
        assert!(
            matches!(e[2].view(), ReprView::Nil),
            "table Flags must be []"
        );
        assert!(matches!(e[3].view(), ReprView::Nil), "Warnings must be []");
    }

    #[test]
    fn table_no_match_returns_false() {
        // OTP: match_spec_test([a], [{[b], [], ['$_']}], table) = {ok, false, [], []}.
        // Head [b] does not match the object [a]; body '$_' (whole object) is a
        // valid result so the spec compiles cleanly.
        let ms = spec(
            list(vec![atom_str("b")]),
            Term::nil(),
            list(vec![atom_str("$_")]),
        );
        let object = list(vec![atom_str("a")]);
        let t = run(object, ms, "table");
        let e = as_tuple(&t);
        assert!(atom_eq(&e[0], "ok"));
        assert!(
            atom_eq(&e[1], "false"),
            "no match must yield the atom false"
        );
    }

    #[test]
    fn trace_emit_true_no_flags() {
        // Body [] -> emit unchanged -> {ok, true, [], []}.
        let ms = spec(list(vec![atom_str("$1")]), Term::nil(), Term::nil());
        let object = list(vec![atom_str("a")]);
        let t = run(object, ms, "trace");
        let e = as_tuple(&t);
        assert!(atom_eq(&e[0], "ok"));
        assert!(atom_eq(&e[1], "true"), "empty body emits -> true");
        assert!(matches!(e[2].view(), ReprView::Nil), "no flags");
    }

    #[test]
    fn trace_return_trace_sets_flag() {
        // Body [{return_trace}] -> {ok, true, [return_trace], []}.
        let ret_trace = Term::tuple(vec![atom_str("return_trace")]);
        let ms = spec(
            list(vec![atom_str("$1")]),
            Term::nil(),
            list(vec![ret_trace]),
        );
        let object = list(vec![atom_str("a")]);
        let t = run(object, ms, "trace");
        let e = as_tuple(&t);
        assert!(atom_eq(&e[0], "ok"));
        // Flags must be [return_trace].
        match e[2].view() {
            ReprView::Cons(h, tl) => {
                assert!(atom_eq(h, "return_trace"), "flag must be return_trace");
                assert!(matches!(tl.view(), ReprView::Nil), "single flag");
            }
            other => panic!("Flags must be [return_trace], got {other:?}"),
        }
    }

    #[test]
    fn trace_message_term_appended() {
        // Body [{message, hello}] -> {ok, hello, [], []}.
        let msg = Term::tuple(vec![atom_str("message"), atom_str("hello")]);
        let ms = spec(list(vec![atom_str("$1")]), Term::nil(), list(vec![msg]));
        let object = list(vec![atom_str("a")]);
        let t = run(object, ms, "trace");
        let e = as_tuple(&t);
        assert!(atom_eq(&e[0], "ok"));
        assert!(atom_eq(&e[1], "hello"), "message term must be the Result");
    }

    #[test]
    fn trace_no_match_returns_false() {
        // Head [b] vs args [a] -> {ok, false, [], []}.
        let ms = spec(list(vec![atom_str("b")]), Term::nil(), Term::nil());
        let object = list(vec![atom_str("a")]);
        let t = run(object, ms, "trace");
        let e = as_tuple(&t);
        assert!(atom_eq(&e[0], "ok"));
        assert!(atom_eq(&e[1], "false"), "no match suppresses -> false");
    }

    #[test]
    fn malformed_spec_returns_error_shape() {
        // A non-list spec is malformed -> {error, [{error, CharList}]}.
        let t = run(Term::nil(), atom_str("not_a_list"), "trace");
        let e = as_tuple(&t);
        assert_eq!(e.len(), 2, "error result is a 2-tuple");
        assert!(atom_eq(&e[0], "error"), "tag must be error");
        // The reason list carries {error, CharList} pairs.
        match e[1].view() {
            ReprView::Cons(h, _) => {
                let pair = as_tuple(h);
                assert!(atom_eq(&pair[0], "error"), "reason pair tagged error");
                assert!(
                    matches!(pair[1].view(), ReprView::Nil | ReprView::Cons(_, _)),
                    "reason must be a charlist"
                );
            }
            other => panic!("error reasons must be a non-empty list, got {other:?}"),
        }
    }

    /// The exact pattern `et_selector:make_pattern({et, max})` produces:
    /// `[{['$1','_','_','_','_'], [{'<','$1',Level}], []}]`. `dbg:lint_tp`
    /// validates it via `match_spec_test([], Pattern, trace)`; the result must
    /// be `{ok, _, _, _}`, never `{error, _}` (the et_collector trace_global
    /// blocker).
    #[test]
    fn et_make_pattern_validates_ok() {
        let head = list(vec![
            atom_str("$1"),
            atom_str("_"),
            atom_str("_"),
            atom_str("_"),
            atom_str("_"),
        ]);
        let guard = Term::tuple(vec![atom_str("<"), atom_str("$1"), Term::from(100_i64)]);
        let ms = spec(head, list(vec![guard]), Term::nil());
        // dbg:lint_tp matches against [] (empty arg list).
        let t = run(Term::nil(), ms, "trace");
        let e = as_tuple(&t);
        assert!(
            atom_eq(&e[0], "ok"),
            "the et trace pattern must validate ok, got {e:?}"
        );
    }
}
