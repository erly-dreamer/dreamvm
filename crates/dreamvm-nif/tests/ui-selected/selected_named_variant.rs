use dreamvm_nif::Decode;

#[derive(Decode)]
pub enum Supported<T> {
    Data { value: T },
    Other { enabled: bool },
}

fn assert_decode<T: Decode>() {}

fn main() {
    assert_decode::<Supported<u64>>();
}
