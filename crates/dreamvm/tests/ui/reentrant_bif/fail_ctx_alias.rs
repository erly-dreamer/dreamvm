use dreamvm::bif::{BifAsyncCtx, bif};

type Alias<'a> = BifAsyncCtx<'a>;

#[bif(module = "native_probe", schedule = "fiber")]
fn invalid(_ctx: &mut Alias<'_>) {}

fn main() {}
