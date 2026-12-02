use dreamvm_nif::Inspect;

#[derive(Inspect)]
pub enum Event {
    #[inspect(skip, redact)]
    Secret(String),
}

fn main() {}
