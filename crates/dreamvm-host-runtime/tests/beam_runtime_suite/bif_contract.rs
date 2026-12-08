//! What a linked `#[bif]` promises BEAM code: a panic raises `error:rust_panic`
//! in the caller and leaves the VM running, and calling a native BIF advances
//! the caller's reductions. Both run from Erlang source compiled by the pinned
//! OTP compiler.

use std::time::Duration;

use dreamvm_bif_macro::bif;
use dreamvm_core_bif::{BifCtx, BifRet, BifVal};
use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::{BeamDecode, BeamEncode};
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(30);

#[bif(raw, module = "bif_contract_native", name = "boom", arity = 1)]
fn boom<'call>(_ctx: &mut BifCtx<'call>, _args: &[BifVal<'call>]) -> BifRet<'call> {
    panic!("bif_contract: deliberate panic");
}

/// Writes to the caller's heap, then panics with the allocation still live.
#[bif(raw, module = "bif_contract_native", name = "alloc_boom", arity = 1)]
fn alloc_boom<'call>(ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    let tuple = ctx.heap.alloc_tuple(&[
        args[0].raw(dreamvm_core_bif::BIF_RAW),
        args[0].raw(dreamvm_core_bif::BIF_RAW),
        args[0].raw(dreamvm_core_bif::BIF_RAW),
    ]);
    let _cell = ctx
        .heap
        .alloc_cons(tuple, args[0].raw(dreamvm_core_bif::BIF_RAW));
    panic!("bif_contract: panic after allocating");
}

#[bif(raw, module = "bif_contract_native", name = "cost1", arity = 1)]
fn cost1<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

const SOURCE: &str = r#"
-module(bif_contract_probe).
-export([caught/0, caught_after_alloc/0, survives/0, uncaught/0, call_reds/1]).

caught() ->
    try bif_contract_native:boom(1) catch error:Reason -> {caught, Reason} end.

%% The heap the BIF wrote to must still be walkable and collectable.
caught_after_alloc() ->
    Live = [{N, lists:seq(1, 20)} || N <- lists:seq(1, 50)],
    R = try bif_contract_native:alloc_boom(Live) catch error:Reason -> Reason end,
    erlang:garbage_collect(),
    {R, Live =:= [{N, lists:seq(1, 20)} || N <- lists:seq(1, 50)]}.

survives() ->
    _ = (catch bif_contract_native:boom(1)),
    _ = (catch bif_contract_native:boom(2)),
    lists:sum(lists:seq(1, 10)).

uncaught() -> bif_contract_native:boom(1).

call_reds(Arg) ->
    R1 = reds(fun() -> bif_contract_native:cost1(Arg) end),
    R2 = reds(fun() -> bif_contract_native:cost1(Arg) end),
    {R1, R2}.

reds(F) ->
    {reductions, A} = process_info(self(), reductions),
    F(),
    {reductions, B} = process_info(self(), reductions),
    B - A.
"#;

fn boot() -> Vm {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start_blocking(VmConfig::new().library_dir(otp.root().join("lib")))
        .expect("VM boots with OTP on the code path");
    vm.node()
        .compile_and_load_blocking(SOURCE, TIMEOUT)
        .expect("probe module loads");
    vm
}

fn call<A: BeamEncode, T: for<'a> BeamDecode<'a>>(
    vm: &Vm,
    function: &str,
    args: &[A],
) -> Result<T, dreamvm_host_runtime::EvalError> {
    vm.node()
        .eval_blocking("bif_contract_probe", function, args, TIMEOUT)
}

const NO_ARGS: &[i64] = &[];

#[test]
fn a_panicking_bif_raises_rust_panic_and_the_vm_survives() {
    let vm = boot();
    let caught: (Atom, Atom) = call(&vm, "caught", NO_ARGS).expect("the call is caught");
    assert_eq!(caught, (atom("caught"), atom("rust_panic")));

    let sum: i64 = call(&vm, "survives", NO_ARGS).expect("later calls still run");
    assert_eq!(sum, 55);

    let uncaught: Result<Atom, _> = call(&vm, "uncaught", NO_ARGS);
    assert!(uncaught.is_err(), "an uncaught panic is an Erlang error");

    let after: i64 = call(&vm, "survives", NO_ARGS).expect("the scheduler outlived the panics");
    assert_eq!(after, 55);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_panic_after_allocating_leaves_the_callers_heap_intact() {
    let vm = boot();
    let (reason, intact): (Atom, Atom) =
        call(&vm, "caught_after_alloc", NO_ARGS).expect("the call is caught");
    assert_eq!(reason, atom("rust_panic"));
    assert_eq!(intact, atom("true"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn bif_call_advances_the_callers_reductions() {
    let vm = boot();
    let (r1, r2): (i64, i64) = call(&vm, "call_reds", &[1_i64]).expect("measured");
    assert!(
        r1 > 0 && r2 > 0,
        "native BIF calls must advance caller reductions (r1={r1}, r2={r2})"
    );

    let list: Vec<i64> = (1..=100).collect();
    let (rl1, rl2): (i64, i64) = call(&vm, "call_reds", &[list]).expect("measured");
    assert!(
        rl1 > 0 && rl2 > 0,
        "list-argument native BIF calls must advance caller reductions (rl1={rl1}, rl2={rl2})"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
