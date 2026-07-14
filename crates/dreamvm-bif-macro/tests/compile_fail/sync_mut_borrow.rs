use dreamvm_bif_macro::bif;

#[bif(module = "demo", name = "mutate", arity = 1, cost = 1)]
fn mutate(value: &mut str) -> usize {
    value.len()
}

fn main() {}
