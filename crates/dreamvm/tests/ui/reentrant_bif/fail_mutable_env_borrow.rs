use dreamvm::bif::{BifEnv, bif};

#[bif(module = "native_probe")]
fn count(_env: &mut BifEnv<'_, '_>, value: &[u8]) -> usize {
    value.len()
}

fn main() {}
