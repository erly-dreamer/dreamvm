//! The facade-only consumer resolves its generated runtime paths through the
//! facade while authored paths (a module constant under a local `inventory`
//! module) are emitted verbatim.
use dreamvm::bif::{BifErr, BifRet, BifVal, CoreBifEnv, bif};

mod inventory {
    pub const MOD: &str = "facade_inv_mod";
}

#[bif(module = crate::inventory::MOD, name = "facade_probe", arity = 1)]
fn facade_probe<'ctx, 'call, 'vm>(
    _env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let _ = BifErr::BadArg;
    BifRet::ok(args[0])
}

fn main() {
    assert_eq!(FACADE_PROBE_MODULE, inventory::MOD);
}
