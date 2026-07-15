use dreamvm_nif::Decode;

#[derive(Decode)]
#[term(default)]
struct Config {
    retries: u32,
}

fn main() {}
