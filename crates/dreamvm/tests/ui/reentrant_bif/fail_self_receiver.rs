use dreamvm::bif::{BifAsyncCtx, bif};

struct S;

impl S {
    #[bif(module = "m")]
    pub async fn f(&self, cx: &mut BifAsyncCtx<'_>) -> u64 {
        let _ = cx;
        0
    }
}

fn main() {}
