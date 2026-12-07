use dreamvm::bif::{BifAsyncCtx, bif};

#[bif(module = "m", typed)]
pub async fn f<T>(cx: &mut BifAsyncCtx<'_>, x: T) -> u64 {
    let _ = (cx, x);
    0
}

fn main() {}
