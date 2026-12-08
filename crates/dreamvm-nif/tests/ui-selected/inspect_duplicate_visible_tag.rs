use dreamvm_nif::Inspect;

#[derive(Inspect)]
pub enum Status {
    Running,
    #[inspect(rename = "running")]
    Active,
}

fn main() {}
