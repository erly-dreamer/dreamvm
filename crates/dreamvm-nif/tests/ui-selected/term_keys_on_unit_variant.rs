use dreamvm_nif::Encode;

#[derive(Encode)]
enum Msg {
    #[term(keys = "binary")]
    Ping,
    Data { payload: u64 },
}

fn main() {}
