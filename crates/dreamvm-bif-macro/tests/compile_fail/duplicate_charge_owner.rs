use dreamvm_bif_macro::bif;

#[bif(
    module = "test",
    charge_owner = "body",
    charge_owner = "continuation"
)]
fn duplicate(value: dreamvm_term::Term) -> dreamvm_term::Term {
    value
}

fn main() {}
