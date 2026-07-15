use dreamvm_nif::Encode;

#[derive(Encode)]
struct Packet {
    #[term(byte_list)]
    values: Vec<u16>,
}

fn main() {}
