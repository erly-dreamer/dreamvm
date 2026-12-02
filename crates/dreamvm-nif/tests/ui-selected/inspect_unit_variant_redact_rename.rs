use dreamvm_nif::Inspect;

#[derive(Inspect)]
pub enum Event {
    #[inspect(redact, rename = "hidden")]
    Secret,
}

fn main() {}
