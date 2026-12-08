use dreamvm_nif::Encode;

#[derive(Encode)]
#[term(keys = "binary")]
enum AllUnit {
    A,
    B,
    C,
}

fn main() {}
