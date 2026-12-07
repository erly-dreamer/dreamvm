use dreamvm::bif::{BifFiberCtx, bif};

#[bif(module = "m", typed, schedule = "thread")]
pub fn f(cx: &mut BifFiberCtx<'_>) -> u64 {
    let _ = cx;
    0
}

fn main() {}
