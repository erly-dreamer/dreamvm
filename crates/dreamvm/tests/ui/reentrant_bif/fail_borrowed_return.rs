use dreamvm::bif::{BifEnv, bif};

#[bif(module = "native_probe")]
fn echo<'call>(_env: &BifEnv<'_, 'call>, value: &'call str) -> &'call str {
    value
}

fn main() {}
