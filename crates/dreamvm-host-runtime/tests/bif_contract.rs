//! What a linked `#[bif]` promises BEAM code: a panic raises `error:rust_panic`
//! in the caller and leaves the VM running, and a declared `cost` is charged to
//! the caller's reductions. Both run from Erlang source compiled by the pinned
//! OTP compiler.

#![cfg(feature = "beam")]

use std::time::Duration;

use dreamvm_bif_macro::bif;
use dreamvm_core_bif::{BifCtx, BifRet, BifVal};
use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::{BeamDecode, BeamEncode};
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(30);

#[bif(module = "bif_contract_native", name = "boom", arity = 1)]
fn boom<'call>(_ctx: &mut BifCtx<'call>, _args: &[BifVal<'call>]) -> BifRet<'call> {
    panic!("bif_contract: deliberate panic");
}

/// Writes to the caller's heap, then panics with the allocation still live.
#[bif(module = "bif_contract_native", name = "alloc_boom", arity = 1)]
fn alloc_boom<'call>(ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    let tuple = ctx
        .heap
        .alloc_tuple(&[args[0].raw(), args[0].raw(), args[0].raw()]);
    let _cell = ctx.heap.alloc_cons(tuple, args[0].raw());
    panic!("bif_contract: panic after allocating");
}

#[bif(module = "bif_contract_native", name = "cost1", arity = 1)]
fn cost1<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

#[bif(module = "bif_contract_native", name = "cost50", arity = 1, cost = 50)]
fn cost50<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

#[bif(
    module = "bif_contract_native",
    name = "cost_len",
    arity = 1,
    cost = "len(arg1) / 2"
)]
fn cost_len<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

const SOURCE: &str = r#"
-module(bif_contract_probe).
-export([caught/0, caught_after_alloc/0, survives/0, uncaught/0, extra/1, extra_len/1]).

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

%% Reductions one call of the named BIF is charged beyond a one-reduction BIF.
extra(cost50) ->
    Base = reds(fun() -> bif_contract_native:cost1(1) end),
    Base2 = reds(fun() -> bif_contract_native:cost1(1) end),
    Cost = reds(fun() -> bif_contract_native:cost50(1) end),
    {Base =:= Base2, Cost - Base}.

extra_len(List) ->
    Base = reds(fun() -> bif_contract_native:cost1(List) end),
    Cost = reds(fun() -> bif_contract_native:cost_len(List) end),
    Cost - Base.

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
fn a_declared_cost_is_charged_to_the_callers_reductions() {
    let vm = boot();
    let (stable, extra): (Atom, i64) = call(&vm, "extra", &[atom("cost50")]).expect("measured");
    assert_eq!(stable, atom("true"), "the baseline measurement is stable");
    assert_eq!(
        extra, 49,
        "cost = 50 charges 49 reductions beyond a one-reduction call"
    );

    let list: Vec<i64> = (1..=100).collect();
    let extra_len: i64 = call(&vm, "extra_len", &[list]).expect("measured");
    assert_eq!(
        extra_len, 49,
        "cost = len(arg1) / 2 over 100 cells charges 50"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
