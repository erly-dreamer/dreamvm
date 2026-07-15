use dreamvm_nif::Decode;

#[derive(Decode)]
struct Packet {
    payload: Option<Vec<u8>>,
}

fn main() {}
