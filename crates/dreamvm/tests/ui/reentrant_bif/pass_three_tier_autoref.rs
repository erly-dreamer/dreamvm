#![forbid(unsafe_code)]

use dreamvm::bif::{BifAsyncCtx, BifCallError, BifErr, TypedBifRaiseError, bif};
use dreamvm::codec::Encode;

pub struct CustomRaiseErr;

impl TypedBifRaiseError for CustomRaiseErr {
    fn into_bif_err(self) -> BifErr {
        BifErr::BadArg
    }
}

#[derive(Encode)]
pub enum DomainErr {
    Rejected,
}

#[bif(module = "ui_pass", typed)]
pub async fn tier_call_err(cx: &mut BifAsyncCtx<'_>, x: u64) -> Result<u64, BifCallError> {
    let _ = cx;
    Ok(x)
}

#[bif(module = "ui_pass", typed)]
pub async fn tier_bif_err(cx: &mut BifAsyncCtx<'_>, x: u64) -> Result<u64, BifErr> {
    let _ = cx;
    if x == 0 { Err(BifErr::BadArg) } else { Ok(x) }
}

#[bif(module = "ui_pass", typed)]
pub async fn tier_custom_raise_err(
    cx: &mut BifAsyncCtx<'_>,
    x: u64,
) -> Result<u64, CustomRaiseErr> {
    let _ = cx;
    if x == 0 {
        Err(CustomRaiseErr)
    } else {
        Ok(x)
    }
}

#[bif(module = "ui_pass", typed)]
pub async fn tier_domain_err(cx: &mut BifAsyncCtx<'_>, x: u64) -> Result<u64, DomainErr> {
    let _ = cx;
    if x == 0 {
        Err(DomainErr::Rejected)
    } else {
        Ok(x)
    }
}

#[bif(module = "ui_pass", typed)]
pub async fn tier_plain_encode(cx: &mut BifAsyncCtx<'_>, x: u64) -> u64 {
    let _ = cx;
    x + 1
}

fn main() {}
