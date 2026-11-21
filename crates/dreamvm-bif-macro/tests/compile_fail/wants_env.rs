//! Compile-fail: `wants_env` was retired and is an unrecognised key.

use dreamvm_bif_macro::bif;
use dreamvm_core_bif::{BifCtx, BifRet, BifVal};

#[bif(module = "erlang", name = "abs", arity = 1, cost = 1, wants_env = true)]
fn bif_abs<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

fn main() {}
