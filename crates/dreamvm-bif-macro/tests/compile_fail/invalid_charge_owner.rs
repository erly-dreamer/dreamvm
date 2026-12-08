//! Compile-fail: `charge_owner` names no owner.

use dreamvm_bif_macro::bif;
use r#type::{BifCtx, BifRet, BifVal};

#[bif(raw, module = "test", arity = 1, charge_owner = "callback")]
fn invalid<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

fn main() {}
