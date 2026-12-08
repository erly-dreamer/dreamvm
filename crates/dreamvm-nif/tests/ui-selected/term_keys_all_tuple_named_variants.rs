use dreamvm_nif::Encode;

#[derive(Encode)]
#[term(keys = "binary")]
enum AllTupleNamed {
    #[term(tuple)]
    A { x: u32, y: u32 },
    #[term(tuple)]
    B { z: i64 },
}

fn main() {}
