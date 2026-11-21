//! Compile-fail: `charge_owner` given twice.

use dreamvm_bif_macro::bif;
use dreamvm_core_bif::{BifCtx, BifRet, BifVal};

#[bif(module = "test", arity = 1, charge_owner = "body", charge_owner = "continuation")]
fn duplicate<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    BifRet::ok(args[0])
}

fn main() {}
