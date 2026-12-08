use dreamvm_nif::Encode;

#[derive(Encode)]
enum Msg {
    #[term(keys = "binary")]
    Pair(u32, u32),
    Data { payload: u64 },
}

fn main() {}
