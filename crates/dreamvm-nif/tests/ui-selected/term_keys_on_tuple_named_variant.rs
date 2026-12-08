use dreamvm_nif::Encode;

#[derive(Encode)]
enum Msg {
    #[term(keys = "binary", tuple)]
    Move { x: i32, y: i32 },
    Data { payload: u64 },
}

fn main() {}
