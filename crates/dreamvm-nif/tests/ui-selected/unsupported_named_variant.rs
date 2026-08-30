use dreamvm_nif::Decode;

#[derive(Decode)]
enum Unsupported {
    Data { value: u64 },
}

fn main() {}
