use dreamvm_nif::Inspect;

#[derive(Inspect)]
pub enum Event {
    Collision {
        key: u64,
        #[inspect(rename = "key")]
        other: u64,
    },
}

fn main() {}
