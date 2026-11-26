use dreamvm_nif::Inspect;

#[derive(Inspect)]
#[inspect(skip)]
pub struct Secret {
    token: String,
}

fn main() {}
