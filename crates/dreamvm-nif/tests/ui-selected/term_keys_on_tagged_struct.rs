use dreamvm_nif::Encode;

#[derive(Encode)]
#[term(tag = "my_tag", keys = "binary")]
struct Tagged {
    value: u64,
}

fn main() {}
