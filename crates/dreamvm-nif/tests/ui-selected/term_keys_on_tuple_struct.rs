use dreamvm_nif::Encode;

#[derive(Encode)]
#[term(keys = "binary")]
struct Pair(i32, i32);

fn main() {}
