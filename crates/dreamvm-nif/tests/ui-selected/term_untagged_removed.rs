use dreamvm_nif::Decode;

#[derive(Decode)]
#[term(untagged)]
pub enum Inbound {
    Sequence(u64),
}

fn main() {}
