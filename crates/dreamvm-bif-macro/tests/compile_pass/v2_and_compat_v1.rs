//! Compile direct v2 and compat-v1 `CoreBifRegistration` callbacks via `dreamvm-core-bif`.
use dreamvm_bif_macro::{bif, bif_module};
use dreamvm_core_bif::compat_v1_shim::{
    CompatBifArgs, CompatNativeCall, CompatOutcome, CompatProcessCtx,
};
use dreamvm_core_bif::{BifCtx, BifDeclaration, BifRet, BifVal, CoreBifEnv, CoreBifFn};
use dreamvm_core_word::RawWord;

bif_module!("default_mod");

#[bif(name = "stmt_default", arity = 1)]
fn stmt_default<'call>(ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    ctx.charge_bytes(256);
    ctx.charge_items(32);
    ctx.charge_work(1);
    BifRet::ok(args[0])
}

bif_module! {
    module: "grouped_mod",
    capability: "demo_cap",

    #[bif(arity = 1)]
    fn grouped_id<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
        BifRet::ok(args[0])
    }
}

#[bif(module = "erlang", name = "v2_id", arity = 1)]
fn v2_id<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

#[bif(module = "erlang", name = "v2_self", arity = 0, wants_process = true)]
fn v2_self<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let _ = env.self_pid;
    BifRet::ok(BifVal::nil())
}

#[bif(module = "erlang", name = "compat_id", arity = 1)]
fn compat_id<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_arg(args, 0)
}

#[bif(module = "erlang", name = "compat_node", arity = 0, wants_process = true)]
fn compat_node<'call>(
    _caller: RawWord,
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
    _process: &mut CompatProcessCtx<'_>,
) -> CompatOutcome<'call> {
    call.return_atom_str("ok")
}

fn main() {
    let _: CoreBifFn = stmt_default_shim;
    let _: CoreBifFn = grouped_id_shim;
    let _: CoreBifFn = v2_id_shim;
    let _: CoreBifFn = v2_self_shim;
    let _: CoreBifFn = compat_id_shim;
    let _: CoreBifFn = compat_node_shim;
    let _: BifDeclaration = V2_ID_BIF;
    assert_eq!(STMT_DEFAULT_MODULE, "default_mod");
    assert_eq!(GROUPED_ID_MODULE, "grouped_mod");
    assert_eq!(V2_ID_ARITY, 1);
    assert_eq!(V2_SELF_ARITY, 0);
    assert_eq!(COMPAT_ID_ARITY, 1);
    assert_eq!(COMPAT_NODE_ARITY, 0);
}
