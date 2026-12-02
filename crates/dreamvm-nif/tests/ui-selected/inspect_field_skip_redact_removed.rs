use dreamvm_nif::Inspect;

#[derive(Inspect)]
pub struct Secret {
    #[inspect(skip, redact)]
    token: String,
}

fn main() {}
