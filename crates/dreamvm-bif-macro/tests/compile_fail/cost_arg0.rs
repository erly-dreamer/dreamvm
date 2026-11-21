//! Compile-fail: a cost expression names `arg0`; arguments are 1-indexed.

use dreamvm_bif_macro::bif;
use dreamvm_core_bif::{BifCtx, BifRet, BifVal};

#[bif(module = "lists", name = "length", arity = 1, cost = "len(arg0)")]
fn bif_length<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

fn main() {}
