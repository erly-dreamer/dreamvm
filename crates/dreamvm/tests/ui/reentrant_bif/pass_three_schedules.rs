#![forbid(unsafe_code)]

use dreamvm::bif::{BifAsyncCtx, BifCallError, BifFiberCtx, BifThreadCtx, bif};

#[bif(module = "ui_pass", typed)]
pub async fn f_async(cx: &mut BifAsyncCtx<'_>, x: u64) -> Result<u64, BifCallError> {
    let _ = cx;
    Ok(x)
}

#[bif(module = "ui_pass", typed, schedule = "async")]
pub async fn f_async_explicit(cx: &mut BifAsyncCtx<'_>) -> u64 {
    let _ = cx;
    1
}

#[bif(module = "ui_pass", typed, schedule = "fiber")]
pub fn f_fiber(cx: &mut BifFiberCtx<'_>, items: Vec<u64>) -> Result<u64, BifCallError> {
    let _ = cx;
    Ok(items.into_iter().sum())
}

#[bif(module = "ui_pass", typed, schedule = "thread")]
pub fn f_thread(cx: &mut BifThreadCtx<'_>, s: String) -> Result<u64, BifCallError> {
    let _ = cx;
    Ok(s.len() as u64)
}

fn main() {}
