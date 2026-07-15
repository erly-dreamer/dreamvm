use dreamvm_bif_macro::bif;

#[bif(module = "demo", name = "produce", arity = 0, cost = 1)]
fn produce() -> Vec<u8> {
    vec![1, 2, 3]
}

fn main() {}
