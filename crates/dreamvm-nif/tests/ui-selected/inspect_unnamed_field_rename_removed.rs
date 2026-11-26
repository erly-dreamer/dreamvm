use dreamvm_nif::Inspect;

#[derive(Inspect)]
pub struct Pair(#[inspect(rename = "first")] u64, u64);

fn main() {}
