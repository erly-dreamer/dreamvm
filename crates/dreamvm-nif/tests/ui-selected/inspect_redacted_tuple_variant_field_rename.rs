use dreamvm_nif::Inspect;

#[derive(Inspect)]
pub enum Event {
    #[inspect(redact)]
    Secret(#[inspect(rename = "first")] String),
}

fn main() {}
