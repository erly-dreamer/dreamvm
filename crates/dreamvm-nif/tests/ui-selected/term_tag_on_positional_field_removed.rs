use dreamvm_nif::Decode;

#[derive(Decode)]
struct Point(u64, #[term(tag = "x")] u64);

fn main() {}
