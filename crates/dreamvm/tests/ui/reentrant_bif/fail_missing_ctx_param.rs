use dreamvm::bif::bif;

#[bif(module = "m", typed)]
pub async fn f(x: u64) -> u64 {
    x
}

fn main() {}
