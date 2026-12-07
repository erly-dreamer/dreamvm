use dreamvm::bif::{BifAsyncCtx, bif};

#[bif(module = "m", typed)]
pub async fn f(cx: &mut BifAsyncCtx<'_>) -> u64 {
    let _ = cx.clone();
    0
}

fn main() {}
