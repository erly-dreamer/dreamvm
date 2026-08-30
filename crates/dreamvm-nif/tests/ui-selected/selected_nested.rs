use dreamvm_nif::{Decode, Encode, SelectedEncodeRecipe};

#[derive(Encode, Decode)]
#[term(tuple)]
struct Envelope {
    sequence: u64,
    nested: Vec<Option<(u64, bool)>>,
}

fn assert_decode<T: Decode>() {}

fn main() {
    assert_decode::<Envelope>();
    let recipe = SelectedEncodeRecipe::try_from_owned(Envelope {
        sequence: 7,
        nested: vec![Some((11, true)), None],
    })
    .unwrap_or_else(|_| panic!("selected nested derive recipe"));
    let (roles, _plan) = recipe.into_parts();
    assert!(roles.is_empty());
}
