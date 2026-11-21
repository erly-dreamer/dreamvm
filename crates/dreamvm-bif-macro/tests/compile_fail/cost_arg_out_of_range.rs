//! Compile-fail: a cost expression names an argument past the arity.

use dreamvm_bif_macro::bif;
use dreamvm_core_bif::{BifCtx, BifRet, BifVal};

#[bif(module = "erlang", name = "foo", arity = 2, cost = "len(arg3)")]
fn bif_foo<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

fn main() {}
