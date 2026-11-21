//! Compile-fail: an unrecognised `#[bif]` key.

use dreamvm_bif_macro::bif;
use dreamvm_core_bif::{BifCtx, BifRet, BifVal};

#[bif(module = "erlang", name = "abs", arity = 1, cost = 1, trapping = true)]
fn bif_abs<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

fn main() {}
