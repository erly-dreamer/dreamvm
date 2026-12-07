use dreamvm::bif::{BifFiberCtx, bif};

#[bif(module = "m", typed, schedule = "fiber")]
pub fn f(cx: &mut BifFiberCtx<'_>, b: &[u8]) -> u64 {
    let _ = (cx, b);
    0
}

fn main() {}
