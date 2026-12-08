//! Static `cost = ...` attributes are rejected in favor of automatic adaptive reduction accounting.
use dreamvm_bif_macro::bif;
use r#type::{BifCtx, BifRet, BifVal};

#[bif(raw, module = "erlang", name = "foo", arity = 1, cost = 10)]
fn foo<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

fn main() {}
