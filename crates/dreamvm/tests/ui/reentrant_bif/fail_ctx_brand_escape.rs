use dreamvm::bif::{BifAsyncCtx, bif};

fn require_static(_: &mut BifAsyncCtx<'static>) {}

#[bif(module = "m", typed)]
pub async fn f(cx: &mut BifAsyncCtx<'_>) -> u64 {
    require_static(cx);
    0
}

fn main() {}
