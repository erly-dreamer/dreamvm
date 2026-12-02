//! Regression: a closure tail-called into a higher-order BIF must resume in
//! the closure's OWN module, not the caller's.
//!
//! Surfaced by the Phoenix.Presence load rig: the Tracker's 1500ms heartbeat
//! crashed with `FunctionClauseError in Phoenix.Tracker.State.down_replicas/1`
//! once 2+ presences were tracked on a single `nonode@nohost` node. The
//! reported stack (`do_push -> Clock.'-inlined-__info__/1-' -> clocks/1 ->
//! down_replicas/1`) was internally impossible: `do_push` calls
//! `State.merge_deltas/2`, not `clocks/1`. The real mechanism: merge_deltas
//! tail-calls `Phoenix.Tracker.Clock.lowerbound/2`, whose body is
//! `Map.merge(c1, c2, fun)` -- a TAIL call (`call_ext_only`) into the
//! higher-order BIF `maps:merge_with/3` with a closure DEFINED IN Clock.
//!
//! DREAM's `ho_tail_apply_fun_call` (the tail-HO-BIF path) restored
//! `cur_module` to the CALLER's module before returning
//! `InterpError::ApplyFunRequested`, and the generic `Err(e)` arm in
//! `Dispatcher::run` then clobbered the `dispatch_module` that
//! `setup_closure_entry` had set to the closure's defining module. The next
//! slot's `Dispatcher::new` took the (wrong) caller module as `cur_module`
//! and decoded the closure body's `ip` against the caller's instruction
//! stream -- garbage return (`min(5,3)` came back as `ok`) or a hard
//! interpreter fault (`InstructionPointerOutOfRange`).
//!
//! This isolates it without Phoenix: `cross_module_ho_fun_caller` (the entry
//! / process home module) calls `cross_module_ho_fun_callee:min_clock/2`,
//! whose body tail-calls `maps:merge_with/3` with a min-combiner closure
//! living in the callee module. Two conflicting keys force the closure to be
//! invoked twice (the second via the resume-sentinel path). OTP returns the
//! element-wise min; before the fix DREAM returned garbage / faulted.

#![cfg(feature = "beam-std")]

use dreamvm_host_runtime::core_vm::VmIsolate;
use erly_etf::Term as EtfTerm;

#[path = "support/selected_value.rs"]
mod selected_value;

fn load_pair() -> VmIsolate {
    let mut vm = VmIsolate::new();
    vm.load_bytes(
        dreamvm_test_support::fixtures::otp_fixture_bytes("maps")
            .expect("otp/maps fixture present"),
        "maps",
    )
    .expect("load OTP maps wrapper");
    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("cross_module_ho_fun_callee"),
        "cross_module_ho_fun_callee",
    )
    .expect("load callee");
    vm.load_bytes(
        dreamvm_test_support::fixtures::fixture_bytes("cross_module_ho_fun_caller"),
        "cross_module_ho_fun_caller",
    )
    .expect("load caller");
    vm
}

#[test]
fn tail_ho_bif_closure_resumes_in_closure_module() {
    let mut vm = load_pair();
    // min_clock(#{a=>5,b=>9}, #{a=>3,b=>1}) -> #{a=>3,b=>1}; caller returns
    // {maps:get(a,M), maps:get(b,M)} = {3, 1}.
    let result = selected_value::run_etf(
        &mut vm,
        "cross_module_ho_fun_caller",
        "min_clock_two_keys",
        &[],
    )
    .expect("call returns normally");

    let result = selected_value::into_etf(result);
    let EtfTerm::Tuple(elems) = &result else {
        panic!(
            "expected `{{3, 1}}`, got {result:?} -- the closure ran against \
             the caller's module instead of its own (tail-HO-BIF cross-module \
             closure dispatch bug)"
        );
    };
    assert_eq!(elems.len(), 2, "expected a 2-tuple, got {result:?}");
    assert_eq!(
        selected_value::etf_int(&elems[0]),
        Some(3),
        "min(5,3) should be 3, got {result:?}"
    );
    assert_eq!(
        selected_value::etf_int(&elems[1]),
        Some(1),
        "min(9,1) should be 1, got {result:?}"
    );
}
