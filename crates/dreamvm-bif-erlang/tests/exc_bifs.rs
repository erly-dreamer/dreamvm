//! Tests for `erlang:error/1`, `erlang:throw/1`, `erlang:exit/1`.
//!
//! Coverage:
//! - Each BIF always returns `Err`.
//! - `error/1`: class is Error, value matches the argument.
//! - `throw/1`: class is Throw, value matches the argument.
//! - `exit/1`: class is Exit, value matches the argument.
//! - Exception flag shapes match OTP's `EXC_ERROR`, `EXC_THROWN`, `EXC_EXIT`.

mod mock_interner;

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BIF_REGISTRY, ProcessBifKind, ProcessBifTable};
use dreamvm_error::Class;
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_term::{ReprOwned, ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn atom_term(name: &str) -> Term {
    let a = Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom");
    Term::atom(a)
}

fn find_bif(function: &str, arity: u32) -> dreamvm_bif_erlang::BifEntry {
    *BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF erlang:{function}/{arity} not in registry"))
}

fn call_err(function: &str, args: &[Term]) -> dreamvm_error::Exception {
    (find_bif(function, 1).func)(args)
        .into_sync_result()
        .unwrap_err()
}

fn call_process_bif(function: &str, arity: u32, args: &[Term]) -> dreamvm_error::NativeOutcome {
    let bifs = ProcessBifTable::new();
    let idx = bifs
        .lookup("erlang", function, arity)
        .unwrap_or_else(|| panic!("BIF erlang:{function}/{arity} not in ProcessBifTable"));
    assert_eq!(bifs.kind(idx), Some(ProcessBifKind::Table));

    let mut processes = ProcessTable::new(Arc::new(AtomTable::default()));
    let caller = processes.spawn(SpawnOpts::default());
    bifs.dispatch(
        idx,
        &caller,
        args,
        &mut dreamvm_process::ResidentOps::bind(&mut processes, None),
    )
}

// ---------------------------------------------------------------------------
// erlang:error/1
// ---------------------------------------------------------------------------

#[test]
fn error_1_always_raises() {
    let result = (find_bif("error", 1).func)(&[int(42)]);
    assert!(
        result.into_sync_result().is_err(),
        "erlang:error/1 must always return Err"
    );
}

#[test]
fn error_1_class_is_error() {
    let ex = call_err("error", &[int(42)]);
    assert_eq!(ex.class, Class::Error);
}

#[test]
fn error_1_value_is_the_reason_term() {
    let ex = call_err("error", &[int(99)]);
    assert_eq!(ex.value, int(99));
}

#[test]
fn error_1_value_is_atom_reason() {
    let reason = atom_term("my_error");
    let ex = (find_bif("error", 1).func)(std::slice::from_ref(&reason))
        .into_sync_result()
        .unwrap_err();
    assert_eq!(ex.class, Class::Error);
    assert_eq!(ex.value, reason);
}

#[test]
fn error_1_has_savetrace_and_log_flags() {
    // Matches OTP's EXC_ERROR: EXF_SAVETRACE | EXF_LOG.
    // OTP source: bif.c line 1429: BIF_ERROR(BIF_P, EXC_ERROR).
    let ex = call_err("error", &[int(0)]);
    assert!(ex.flags.is_savetrace(), "error/1 must have SAVETRACE flag");
    assert!(ex.flags.is_log(), "error/1 must have LOG flag");
}

#[test]
fn error_1_cost_is_1() {
    assert_eq!(find_bif("error", 1).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:error/2
//
// error/2 is like error/1 except the second argument (Args) is the argument
// list associated with the current function in the stacktrace's top frame.
// The try/catch-visible reason is exactly the first argument; OTP splits the
// {Reason, Args} fvalue tuple back apart in build_stacktrace, so a catch sees
// error:Reason identically to error/1. OTP source: bif.c:1438 (error_2),
// error.h:122 (EXC_ERROR_2 = EXC_ERROR | EXF_ARGLIST), beam_common.c:477-494.
// ---------------------------------------------------------------------------

fn error_2(reason: Term, args: Term) -> dreamvm_error::Exception {
    (find_bif("error", 2).func)(&[reason, args])
        .into_sync_result()
        .unwrap_err()
}

#[test]
fn error_2_always_raises() {
    let result = (find_bif("error", 2).func)(&[int(42), Term::nil()]);
    assert!(
        result.into_sync_result().is_err(),
        "erlang:error/2 must always return Err"
    );
}

#[test]
fn error_2_class_is_error() {
    let ex = error_2(int(42), Term::nil());
    assert_eq!(ex.class, Class::Error);
}

#[test]
fn error_2_reason_is_first_arg_atom() {
    // Mirrors exceptions:raise_error_with_args/0 -> erlang:error(my_reason, [1,2]).
    let reason = atom_term("my_reason");
    // [1, 2] as a proper cons chain terminated by nil.
    let args = Term::cons(int(1), Term::cons(int(2), Term::nil()));
    let ex = error_2(reason.clone(), args);
    assert_eq!(ex.class, Class::Error);
    assert_eq!(
        ex.value, reason,
        "error/2 reason visible to catch is the first arg, not the {{Reason, Args}} tuple"
    );
}

#[test]
fn error_2_reason_ignores_none_args() {
    // Args may be the atom `none` (use arity in the stacktrace). Reason is
    // still just the first argument.
    let reason = atom_term("boom");
    let ex = error_2(reason.clone(), atom_term("none"));
    assert_eq!(ex.value, reason);
}

#[test]
fn error_2_has_savetrace_and_log_flags() {
    // Same flag shape as error/1: EXC_ERROR_2 carries EXF_SAVETRACE | EXF_LOG.
    let ex = error_2(int(0), Term::nil());
    assert!(ex.flags.is_savetrace(), "error/2 must have SAVETRACE flag");
    assert!(ex.flags.is_log(), "error/2 must have LOG flag");
}

#[test]
fn error_2_cost_is_1() {
    assert_eq!(find_bif("error", 2).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:throw/1
// ---------------------------------------------------------------------------

#[test]
fn throw_1_always_raises() {
    let result = (find_bif("throw", 1).func)(&[int(42)]);
    assert!(
        result.into_sync_result().is_err(),
        "erlang:throw/1 must always return Err"
    );
}

#[test]
fn throw_1_class_is_throw() {
    let ex = call_err("throw", &[int(7)]);
    assert_eq!(ex.class, Class::Throw);
}

#[test]
fn throw_1_value_is_the_thrown_value() {
    let ex = call_err("throw", &[int(42)]);
    assert_eq!(ex.value, int(42));
}

#[test]
fn throw_1_has_savetrace_and_thrown_flags() {
    // Matches OTP's EXC_THROWN: EXF_SAVETRACE | EXF_THROWN.
    // OTP source: bif.c line 4125: BIF_ERROR(BIF_P, EXC_THROWN).
    let ex = call_err("throw", &[int(0)]);
    assert!(ex.flags.is_savetrace(), "throw/1 must have SAVETRACE flag");
    assert!(ex.flags.is_thrown(), "throw/1 must have THROWN flag");
    assert!(!ex.flags.is_log(), "throw/1 must NOT have LOG flag");
}

#[test]
fn throw_1_cost_is_1() {
    assert_eq!(find_bif("throw", 1).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:exit/1
// ---------------------------------------------------------------------------

#[test]
fn exit_1_always_raises() {
    let result = (find_bif("exit", 1).func)(&[int(42)]);
    assert!(
        result.into_sync_result().is_err(),
        "erlang:exit/1 must always return Err"
    );
}

#[test]
fn exit_1_class_is_exit() {
    let ex = call_err("exit", &[int(7)]);
    assert_eq!(ex.class, Class::Exit);
}

#[test]
fn exit_1_value_is_the_exit_reason() {
    let ex = call_err("exit", &[int(42)]);
    assert_eq!(ex.value, int(42));
}

#[test]
fn exit_1_has_savetrace_no_log_flag() {
    // Matches OTP's EXC_EXIT: EXF_SAVETRACE but NOT EXF_LOG.
    // OTP source: bif.c line 1529: BIF_ERROR(BIF_P, EXC_EXIT).
    let ex = call_err("exit", &[int(0)]);
    assert!(ex.flags.is_savetrace(), "exit/1 must have SAVETRACE flag");
    assert!(!ex.flags.is_log(), "exit/1 must NOT have LOG flag");
}

// ---------------------------------------------------------------------------
// erlang:raise/3 stacktrace validation
// ---------------------------------------------------------------------------

fn call_raise_3(class: Term, reason: Term, stacktrace: Term) -> dreamvm_error::Exception {
    let entry = find_bif("raise", 3);
    (entry.func)(&[class, reason, stacktrace])
        .into_sync_result()
        .unwrap_err()
}

fn tuple(elems: Vec<Term>) -> Term {
    Term::tuple(elems)
}

fn cons(head: Term, tail: Term) -> Term {
    Term::cons(head, tail)
}

fn nil() -> Term {
    Term::nil()
}

fn list(elems: Vec<Term>) -> Term {
    elems.into_iter().rev().fold(nil(), |acc, e| cons(e, acc))
}

fn mfa_atom_idx(name: &str) -> dreamvm_term::AtomIndex {
    dreamvm_term::AtomIndex::pack(
        Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom"),
        0,
        0,
    )
}

// A valid `{M, F, A}` stacktrace entry must be accepted: raise re-raises the
// given class/reason, NOT badarg. OTP ref: bif.c:1587-1600 (case 3, M/F/A).
#[test]
fn raise_3_accepts_valid_mfa_stacktrace() {
    let st = list(vec![tuple(vec![
        atom_term("mymod"),
        atom_term("myfun"),
        int(2),
    ])]);
    let ex = call_raise_3(atom_term("error"), atom_term("oops"), st);
    assert_eq!(
        ex.class,
        Class::Error,
        "valid stacktrace re-raises the class"
    );
    assert_eq!(ex.value, atom_term("oops"));
}

// An empty stacktrace `[]` is a valid proper list and must be accepted.
#[test]
fn raise_3_accepts_empty_stacktrace() {
    let ex = call_raise_3(atom_term("throw"), int(7), nil());
    assert_eq!(ex.class, Class::Throw);
    assert_eq!(ex.value, int(7));
}

// A stacktrace element that is not a tuple must yield badarg.
// OTP ref: bif.c:1576 (is_not_tuple(t) goto error).
#[test]
fn raise_3_rejects_non_tuple_entry() {
    let st = list(vec![int(42)]);
    let ex = call_raise_3(atom_term("error"), atom_term("oops"), st);
    assert_eq!(ex.class, Class::Error);
    assert_eq!(
        ex.value,
        atom_term("badarg"),
        "non-tuple stacktrace entry must raise badarg"
    );
}

// A 3-tuple whose first two elements are not atoms (and first is not a fun)
// must yield badarg. OTP ref: bif.c:1593-1599.
#[test]
fn raise_3_rejects_mfa_with_non_atom_module() {
    let st = list(vec![tuple(vec![int(1), int(2), int(3)])]);
    let ex = call_raise_3(atom_term("error"), atom_term("oops"), st);
    assert_eq!(ex.value, atom_term("badarg"));
}

// A 5-tuple is not an accepted arity and must yield badarg.
// OTP ref: bif.c:1607 (default: goto error).
#[test]
fn raise_3_rejects_wrong_arity_tuple() {
    let st = list(vec![tuple(vec![
        atom_term("m"),
        atom_term("f"),
        int(0),
        nil(),
        nil(),
    ])]);
    let ex = call_raise_3(atom_term("error"), atom_term("oops"), st);
    assert_eq!(ex.value, atom_term("badarg"));
}

// An improper list (tail is not []) must yield badarg.
// OTP ref: bif.c:1614 (is_not_nil(l) goto error).
#[test]
fn raise_3_rejects_improper_list() {
    let st = cons(
        tuple(vec![atom_term("m"), atom_term("f"), int(0)]),
        int(99), // improper tail
    );
    let ex = call_raise_3(atom_term("error"), atom_term("oops"), st);
    assert_eq!(ex.value, atom_term("badarg"));
}

// A fun-form {Fun, Args} entry must be accepted.
// OTP ref: bif.c:1579-1586 (case 2, fun first element).
#[test]
fn raise_3_accepts_fun_args_entry() {
    let fun = Term::fun(dreamvm_term::FunClosure {
        module: mfa_atom_idx("m"),
        function: mfa_atom_idx("f"),
        arity: 0,
        fun_label: 0,
        env: vec![],
        index: 0,
        old_index: 0,
        old_uniq: 0,
        new_uniq: None,
        kind: dreamvm_term::FunKind::Local,
        creator: None,
    });
    let st = list(vec![tuple(vec![fun, nil()])]);
    let ex = call_raise_3(atom_term("error"), atom_term("oops"), st);
    assert_eq!(ex.class, Class::Error);
    assert_eq!(ex.value, atom_term("oops"));
}

#[test]
fn exit_1_cost_is_1() {
    assert_eq!(find_bif("exit", 1).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:fun_info/2
// ---------------------------------------------------------------------------

fn local_fun(env: Vec<Term>) -> Term {
    Term::fun(dreamvm_term::FunClosure {
        module: mfa_atom_idx("mymod"),
        function: mfa_atom_idx("-fun-0-"),
        arity: 2,
        fun_label: 7,
        env,
        index: 3,
        old_index: -17,
        old_uniq: 99,
        new_uniq: None,
        kind: dreamvm_term::FunKind::Local,
        creator: None,
    })
}

fn external_fun() -> Term {
    external_fun_of_arity(2)
}

fn external_fun_of_arity(arity: u32) -> Term {
    Term::fun(dreamvm_term::FunClosure {
        module: mfa_atom_idx("lists"),
        function: mfa_atom_idx("map"),
        arity,
        fun_label: u32::MAX,
        env: vec![],
        index: 0,
        old_index: 0,
        old_uniq: 0,
        new_uniq: None,
        kind: dreamvm_term::FunKind::External,
        creator: None,
    })
}

fn fun_info(fun: &Term, key: &str) -> Term {
    let br = call_process_bif("fun_info", 2, &[fun.clone(), atom_term(key)]);
    let res = match br {
        dreamvm_error::NativeOutcome::Return(t) => t,
        dreamvm_error::NativeOutcome::Except(e) => {
            panic!("fun_info/2 must succeed for a fun + known key: {e:?}")
        }
        dreamvm_error::NativeOutcome::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::NativeOutcome::Yielding(_) => {
            unreachable!("fun_info does not yield CPU continuations")
        }
        dreamvm_error::NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        dreamvm_error::NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    };
    // Result is `{Key, Val}`; return Val.
    match res.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(elems[0], atom_term(key), "fun_info tuple tag must echo key");
            elems[1].clone()
        }
        other => panic!("fun_info/2 must return a 2-tuple, got {other:?}"),
    }
}

#[test]
fn fun_info_type_local_vs_external() {
    assert_eq!(fun_info(&local_fun(vec![]), "type"), atom_term("local"));
    assert_eq!(fun_info(&external_fun(), "type"), atom_term("external"));
}

#[test]
fn fun_info_local_index_uniq_arity() {
    let f = local_fun(vec![]);
    assert_eq!(fun_info(&f, "index"), int(-17));
    assert_eq!(fun_info(&f, "uniq"), int(99));
    assert_eq!(fun_info(&f, "new_index"), int(3));
    assert_eq!(fun_info(&f, "arity"), int(2));
    assert_eq!(fun_info(&f, "module"), atom_term("mymod"));
}

#[test]
fn fun_info_external_index_and_uniq_are_undefined() {
    let f = external_fun();
    assert_eq!(fun_info(&f, "index"), atom_term("undefined"));
    assert_eq!(fun_info(&f, "uniq"), atom_term("undefined"));
    assert_eq!(fun_info(&f, "pid"), atom_term("undefined"));
    // arity and module are defined for external funs too.
    assert_eq!(fun_info(&f, "arity"), int(2));
    assert_eq!(fun_info(&f, "module"), atom_term("lists"));
}

#[test]
fn external_etf_arity_256_introspection_uses_callable_low_byte() {
    let f = external_fun_of_arity(256);
    assert_eq!(fun_info(&f, "arity"), int(0));

    let result = (find_bif("fun_info_mfa", 1).func)(&[f]);
    let dreamvm_error::NativeOutcome::Return(mfa) = result else {
        panic!("fun_info_mfa/1 must return directly")
    };
    let ReprView::Tuple(parts) = mfa.view() else {
        panic!("fun_info_mfa/1 must return an MFA tuple")
    };
    assert_eq!(parts[0], atom_term("lists"));
    assert_eq!(parts[1], atom_term("map"));
    assert_eq!(parts[2], int(0));
}

#[test]
fn fun_info_env_returns_captured_vars() {
    let f = local_fun(vec![int(10), int(20)]);
    assert_eq!(fun_info(&f, "env"), list(vec![int(10), int(20)]));
    // External funs carry no env.
    assert_eq!(fun_info(&external_fun(), "env"), nil());
}

#[test]
fn fun_info_new_uniq_returns_undefined_for_unknown_md5() {
    // Test fixtures construct closures without populating `new_uniq` (the
    // 16-byte module MD5 is only attached when `op_make_fun3` runs against a
    // loaded `DreamModule`). With no MD5 available, OTP returns
    // `{new_uniq, undefined}`; we do the same.
    let val = call_process_bif("fun_info", 2, &[local_fun(vec![]), atom_term("new_uniq")]);
    let t = match val {
        dreamvm_error::NativeOutcome::Return(t) => t,
        other => panic!("fun_info(new_uniq) must return a Term, got {other:?}"),
    };
    // Expect {new_uniq, undefined} tuple shape.
    let ReprView::Tuple(elems) = t.view() else {
        panic!("expected {{new_uniq, undefined}} tuple, got {:?}", t);
    };
    assert_eq!(elems.len(), 2);
    assert!(
        matches!(elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "undefined"),
        "expected undefined value, got {:?}",
        elems[1]
    );
}

#[test]
fn fun_info_non_fun_is_badarg() {
    let res = call_process_bif("fun_info", 2, &[int(42), atom_term("type")]);
    assert!(
        res.into_sync_result().is_err(),
        "fun_info/2 on a non-fun must raise badarg"
    );
}

#[test]
fn fun_info_refc_local_is_one_external_is_undefined() {
    // OTP `erl_bif_info.c` `fun_info_2` case `am_refc`:
    //   local fun  -> make_small(1)   => {refc, 1}
    //   external   -> am_undefined    => {refc, undefined}
    // Verified against OTP 29.0.5 oracle (funrefc:main/0).
    assert_eq!(fun_info(&local_fun(vec![]), "refc"), int(1));
    assert_eq!(fun_info(&external_fun(), "refc"), atom_term("undefined"));
}

#[test]
fn fun_info_name_local_and_external() {
    // OTP returns the MFA function atom for `name` (the compiler-generated
    // `-fun-N-` name for a local fun; the captured target for an external
    // `fun M:F/A`). `erl_bif_info.c` `fun_info_2` case `am_name`.
    assert_eq!(fun_info(&local_fun(vec![]), "name"), atom_term("-fun-0-"));
    assert_eq!(fun_info(&external_fun(), "name"), atom_term("map"));
}
