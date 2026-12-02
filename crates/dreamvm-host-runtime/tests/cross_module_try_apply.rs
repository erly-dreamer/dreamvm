//! Phase 3 iter 11 reproduction: cross-module try-catch over `apply/3`.
//!
//! The kernel-boot failure traced in iter 11 showed `master_init`'s
//! `(catch apply(Mod, start, [Type, Args]))` failing to catch a
//! `case_clause` error raised deep in the apply'd module's descent --
//! the error escaped the master as a process exit instead of being
//! handed to the catch arm. A self-test inside master_init confirmed
//! local try-catch fires; the gap is specifically in exception
//! propagation across an `apply/3`-dispatched cross-module boundary.
//!
//! This test isolates the four failure modes (error / throw / exit /
//! case_clause) without the kernel-boot chain in the way. Each case
//! calls `cross_module_try_caller:catch_apply_*/0`, which wraps
//! `apply(cross_module_try_callee, ..., [])` in a `try ... catch
//! C:R:_ -> {caught, C, R} end`. Expected outcome in OTP: the catch
//! arm fires with the raising class and reason.
//!
//! Today (pre-fix): one or more of these returns the unwrapped error
//! (the catch never fired), which is the iter-11 bug. When the test
//! goes green, the apply/3 propagation fix is in.

#![cfg(feature = "beam-std")]

use dreamvm_host_runtime::core_vm::VmIsolate;
use erly_etf::Term as EtfTerm;

#[path = "support/selected_value.rs"]
mod selected_value;

fn load_pair() -> VmIsolate {
    let mut vm = VmIsolate::new();
    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("cross_module_try_callee"),
        "cross_module_try_callee",
    )
    .expect("load callee");
    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("cross_module_try_caller"),
        "cross_module_try_caller",
    )
    .expect("load caller");
    vm
}

/// Assert the result is `{caught, ExpectedClass, ExpectedReason}`.
fn assert_caught(result: selected_value::VmRunValue, expected_class: &str, expected_reason: &str) {
    let result = selected_value::into_etf(result);
    let EtfTerm::Tuple(elems) = &result else {
        panic!(
            "expected `{{caught, {expected_class}, {expected_reason}}}`, got {result:?} \
             -- the catch arm did not fire (iter-11 bug: cross-module apply/3 \
             exception propagation)"
        );
    };
    assert_eq!(elems.len(), 3, "expected 3-tuple, got {result:?}");
    let tag = match &elems[0] {
        EtfTerm::Atom(a) => a.as_str().to_string(),
        _ => panic!("expected atom tag, got {:?}", elems[0]),
    };
    assert_eq!(tag, "caught", "expected `caught` tag, got {tag:?}");
    let class = match &elems[1] {
        EtfTerm::Atom(a) => a.as_str().to_string(),
        _ => panic!("expected atom class, got {:?}", elems[1]),
    };
    assert_eq!(class, expected_class, "wrong class in {result:?}");
    let reason = match &elems[2] {
        EtfTerm::Atom(a) => a.as_str().to_string(),
        other => format!("{other:?}"),
    };
    assert_eq!(reason, expected_reason, "wrong reason in {result:?}");
}

#[test]
fn cross_module_apply_propagates_error_to_try_catch() {
    let mut vm = load_pair();
    let result =
        selected_value::run_etf(&mut vm, "cross_module_try_caller", "catch_apply_error", &[])
            .expect("call returns normally");
    assert_caught(result, "error", "boom");
}

#[test]
fn cross_module_apply_propagates_throw_to_try_catch() {
    let mut vm = load_pair();
    let result =
        selected_value::run_etf(&mut vm, "cross_module_try_caller", "catch_apply_throw", &[])
            .expect("call returns normally");
    assert_caught(result, "throw", "boom");
}

#[test]
fn cross_module_apply_propagates_exit_to_try_catch() {
    let mut vm = load_pair();
    let result =
        selected_value::run_etf(&mut vm, "cross_module_try_caller", "catch_apply_exit", &[])
            .expect("call returns normally");
    assert_caught(result, "exit", "boom");
}

#[test]
fn cross_module_apply_propagates_case_clause_to_try_catch() {
    // The iter-11 surface: a case_clause raised inside the apply'd module
    // must propagate through the apply/3 boundary back to the caller's
    // catch. Returns `{caught, error, {case_clause, {error, callback_crashed}}}`
    // on green.
    let mut vm = load_pair();
    let result = selected_value::run_etf(
        &mut vm,
        "cross_module_try_caller",
        "catch_apply_case_clause",
        &[],
    )
    .expect("call returns normally");

    // The reason here is a compound term, so match the 3-tuple shape and
    // probe the class atom directly rather than reusing assert_caught.
    let result = selected_value::into_etf(result);
    let EtfTerm::Tuple(elems) = &result else {
        panic!(
            "expected `{{caught, error, {{case_clause, _}}}}`, got {result:?} \
             -- the catch arm did not fire (iter-11 bug)"
        );
    };
    assert_eq!(elems.len(), 3, "expected 3-tuple, got {result:?}");
    let tag = match &elems[0] {
        EtfTerm::Atom(a) => a.as_str().to_string(),
        _ => panic!("expected atom tag, got {:?}", elems[0]),
    };
    assert_eq!(tag, "caught");
    let class = match &elems[1] {
        EtfTerm::Atom(a) => a.as_str().to_string(),
        _ => panic!("expected atom class, got {:?}", elems[1]),
    };
    assert_eq!(class, "error");
    // The reason must be `{case_clause, _}` (the value that didn't match).
    let EtfTerm::Tuple(reason_elems) = &elems[2] else {
        panic!("reason was not a tuple: {result:?}");
    };
    let reason_tag = match &reason_elems[0] {
        EtfTerm::Atom(a) => a.as_str().to_string(),
        _ => panic!("reason head not atom: {result:?}"),
    };
    assert_eq!(
        reason_tag, "case_clause",
        "reason head should be case_clause, got {reason_tag}"
    );
}

#[test]
fn cross_module_call_propagates_case_clause_through_inner_throw_only_try() {
    // Control for the apply/3 case below: same callee, but invoked via a
    // direct cross-module call. If this passes while the apply/3 version
    // fails, the bug is specifically in apply/3 + class-mismatch +
    // inner-try re-raise interaction.
    let mut vm = load_pair();
    let result = selected_value::run_etf(
        &mut vm,
        "cross_module_try_caller",
        "catch_call_nested_throw_only",
        &[],
    )
    .expect("call returns normally");

    let result = selected_value::into_etf(result);
    let EtfTerm::Tuple(elems) = &result else {
        panic!("expected `{{caught, error, _}}`, got {result:?}");
    };
    let tag = match &elems[0] {
        EtfTerm::Atom(a) => a.as_str().to_string(),
        _ => panic!("expected atom tag, got {:?}", elems[0]),
    };
    assert_eq!(tag, "caught");
    let class = match &elems[1] {
        EtfTerm::Atom(a) => a.as_str().to_string(),
        _ => panic!("expected atom class, got {:?}", elems[1]),
    };
    assert_eq!(class, "error");
}

#[test]
fn cross_module_apply_propagates_case_clause_through_inner_throw_only_try() {
    // Iter-11 surface verbatim: the callee runs `case_clause` INSIDE its own
    // try-catch that only matches `throw:R`. Class mismatch -> error
    // escapes the inner try -> our outer catch must fire with
    // `error:case_clause`. If this fails today while the simpler
    // `catch_apply_case_clause` succeeds, the bug is specifically in the
    // class-mismatch + inner-try re-raise + cross-module propagation
    // interaction -- which is exactly what kernel:start ->
    // internal_init_logger looks like.
    let mut vm = load_pair();
    let result = selected_value::run_etf(
        &mut vm,
        "cross_module_try_caller",
        "catch_apply_nested_throw_only",
        &[],
    )
    .expect("call returns normally");

    let result = selected_value::into_etf(result);
    let EtfTerm::Tuple(elems) = &result else {
        panic!(
            "expected `{{caught, error, {{case_clause, _}}}}`, got {result:?} \
             -- iter-11 inner-try propagation broken"
        );
    };
    let tag = match &elems[0] {
        EtfTerm::Atom(a) => a.as_str().to_string(),
        _ => panic!("expected atom tag, got {:?}", elems[0]),
    };
    assert_eq!(
        tag, "caught",
        "expected `caught`, got `{tag}`. Full result: {result:?}. \
         A `wrong_clause_fired` tag here would mean the inner throw-only \
         catch accidentally matched an error-class exception."
    );
    let class = match &elems[1] {
        EtfTerm::Atom(a) => a.as_str().to_string(),
        _ => panic!("expected atom class, got {:?}", elems[1]),
    };
    assert_eq!(class, "error");
}
