use dreamvm::bif::{BifAsyncCtx, bif};

#[bif(module = "m", typed, schedule = "async")]
pub fn f(cx: &mut BifAsyncCtx<'_>) -> u64 {
    let _ = cx;
    0
}

fn main() {}
