use dreamvm_nif::Encode;

#[derive(Encode)]
struct Config {
    #[term(keys = "binary")]
    host: String,
}

fn main() {}
