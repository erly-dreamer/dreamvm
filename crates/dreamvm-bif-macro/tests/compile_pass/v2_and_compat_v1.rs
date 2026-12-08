//! Compile direct v2 `CoreBifRegistration` callbacks via `r#type`.
//!
//! The dev-dependencies this fixture sees are renamed (`r#type`,
//! `inv`), and one module constant lives under a local `inventory` module,
//! so the expansion must resolve its runtime paths to the local dependency
//! names while leaving authored paths like `crate::inventory::MOD` alone.
use dreamvm_bif_macro::{bif, bif_module};
use r#type::{BifCtx, BifDeclaration, BifRet, BifVal, CoreBifEnv, CoreBifFn};

bif_module!("default_mod");

#[bif(raw, name = "stmt_default", arity = 1)]
fn stmt_default<'call>(ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    ctx.charge_bytes(256);
    ctx.charge_items(32);
    ctx.charge_work(1);
    BifRet::ok(args[0])
}

// An authored module named like a runtime crate: the macro must not touch it.
mod inventory {
    pub const MOD: &str = "inv_mod";
}

#[bif(raw, module = crate::inventory::MOD, name = "inv_default", arity = 1)]
fn inv_default<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

bif_module! {
    module: "grouped_mod",
    capability: "demo_cap",

    #[bif(raw, arity = 1)]
    fn grouped_id<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
        BifRet::ok(args[0])
    }
}

#[bif(raw, module = "erlang", name = "v2_id", arity = 1)]
fn v2_id<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

#[bif(raw, module = "erlang", name = "v2_self", arity = 0, wants_process = true)]
fn v2_self<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let _ = env.meta.self_pid;
    BifRet::ok(BifVal::nil())
}

// Authored names that match the generated shim's own parameters.
#[bif(raw, module = "erlang", name = "named_env", arity = 1)]
fn env<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

#[bif(raw, module = "erlang", name = "named_args", arity = 0, wants_process = true)]
fn args<'ctx, 'call, 'vm>(
    _env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    BifRet::ok(BifVal::nil())
}

fn main() {
    let _: CoreBifFn = env_shim;
    let _: CoreBifFn = args_shim;
    let _: CoreBifFn = stmt_default_shim;
    let _: CoreBifFn = inv_default_shim;
    let _: CoreBifFn = grouped_id_shim;
    let _: CoreBifFn = v2_id_shim;
    let _: CoreBifFn = v2_self_shim;
    let _: BifDeclaration = V2_ID_BIF;
    assert_eq!(STMT_DEFAULT_MODULE, "default_mod");
    assert_eq!(INV_DEFAULT_MODULE, inventory::MOD);
    assert_eq!(GROUPED_ID_MODULE, "grouped_mod");
    assert_eq!(V2_ID_ARITY, 1);
    assert_eq!(V2_SELF_ARITY, 0);
}
