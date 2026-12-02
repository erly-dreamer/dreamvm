use dreamvm_nif::Inspect;

#[derive(Inspect)]
pub enum Event {
    #[inspect(redact)]
    Secret {
        key: u64,
        #[inspect(rename = "key")]
        other: u64,
    },
}

fn main() {}
