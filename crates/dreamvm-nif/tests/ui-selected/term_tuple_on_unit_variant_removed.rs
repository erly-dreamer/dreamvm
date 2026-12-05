use dreamvm_nif::Decode;

#[derive(Decode)]
enum Event {
    #[term(tuple)]
    Reset,
}

fn main() {}
