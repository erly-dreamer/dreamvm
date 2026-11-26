use dreamvm_nif::Inspect;

#[derive(Inspect)]
pub enum Event {
    #[inspect(redact)]
    Token(String),
}

fn main() {}
