use dreamvm_bif_macro::bif;

#[bif(module = "demo", name = "borrow", arity = 0, cost = 1)]
fn borrow() -> &'static str {
    "hello"
}

fn main() {}
