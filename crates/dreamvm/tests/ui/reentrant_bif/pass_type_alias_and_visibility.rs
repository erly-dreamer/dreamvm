#![forbid(unsafe_code)]

use dreamvm::bif::{BifAsyncCtx, BifCallError, bif};

type MyAsyncCx<'a> = BifAsyncCtx<'a>;

#[bif(
    module = "ui_pass",
    name = "aliased_private_bif",
    arity = 1,
    visibility = "private_nif",
    error_info = "ui_err_info",
    typed
)]
pub async fn aliased_fn(cx: &mut MyAsyncCx<'_>, x: u64) -> Result<u64, BifCallError> {
    let _ = cx;
    Ok(x + 1)
}

fn main() {}
