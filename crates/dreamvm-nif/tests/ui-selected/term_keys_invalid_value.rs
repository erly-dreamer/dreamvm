use dreamvm_nif::Encode;

#[derive(Encode)]
#[term(keys = "integer")]
struct Config {
    host: String,
}

fn main() {}
