use dreamvm::bif::{BifAsyncCtx, bif};

#[bif(module = "m")]
pub async fn f(cx: &mut BifAsyncCtx<'_>, s: &str) -> u64 {
    let _ = (cx, s);
    0
}

fn main() {}
