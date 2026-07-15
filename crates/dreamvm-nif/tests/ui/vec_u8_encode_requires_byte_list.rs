use dreamvm_nif::{Decode, Encode};

#[derive(Encode, Decode)]
struct Packet {
    payload: Vec<u8>,
}

fn main() {}
