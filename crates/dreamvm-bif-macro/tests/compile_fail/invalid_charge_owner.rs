use dreamvm_bif_macro::bif;

#[bif(module = "test", charge_owner = "callback")]
fn invalid(value: dreamvm_term::Term) -> dreamvm_term::Term {
    value
}

fn main() {}
