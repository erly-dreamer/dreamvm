//! Compile-fail: a module-less `#[bif]` with no `bif_module!` in scope, so `crate::__BIF_MODULE` does not resolve.

use dreamvm_bif_macro::bif;
use dreamvm_core_bif::{BifCtx, BifRet, BifVal};

#[bif(name = "abs", arity = 1, cost = 1)]
fn bif_abs<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

fn main() {}
