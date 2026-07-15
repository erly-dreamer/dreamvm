use dreamvm_bif_macro::bif;

#[bif(module = "demo", name = "consume", arity = 1, cost = 1)]
fn consume(bytes: Vec<u8>) -> u64 {
    bytes.len() as u64
}

fn main() {}
