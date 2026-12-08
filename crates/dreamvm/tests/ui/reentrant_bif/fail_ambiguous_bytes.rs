use dreamvm::bif::bif;

#[bif(module = "native_probe")]
fn size(value: Option<(u8, Vec<u8>)>) -> usize {
    value.map_or(0, |(_, bytes)| bytes.len())
}

#[bif(module = "native_probe")]
fn bytes() -> Option<Vec<u8>> {
    None
}

fn main() {}
