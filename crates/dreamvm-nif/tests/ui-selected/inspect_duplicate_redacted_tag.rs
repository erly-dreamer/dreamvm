use dreamvm_nif::Inspect;

#[derive(Inspect)]
pub enum Status {
    #[inspect(redact)]
    Running(u64),
    #[inspect(rename = "running", redact)]
    Active { secret: bool },
}

fn main() {}
