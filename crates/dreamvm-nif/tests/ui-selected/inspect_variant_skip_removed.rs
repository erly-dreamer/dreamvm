use dreamvm_nif::Inspect;

#[derive(Inspect)]
pub enum Event {
    #[inspect(skip)]
    Hidden(String),
}

fn main() {}
