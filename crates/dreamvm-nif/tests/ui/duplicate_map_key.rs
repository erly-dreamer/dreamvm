use dreamvm_nif::Decode;

#[derive(Decode)]
struct DuplicateKey {
    value: u32,
    #[term(rename = "value")]
    replacement: u32,
}

fn main() {}
