use r#type::{BifCtx, BifRet, BifVal};
use dreamvm_bif_macro::bif;

#[bif(module = "native_probe", arity = 1)]
fn missing_raw<'call>(_: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

fn main() {}
