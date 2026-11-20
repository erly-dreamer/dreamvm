use dreamvm_nif::{Decode, Encode};

#[derive(Encode, Decode)]
pub struct Legal {
    xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx: u32,
}

fn assert_encode<T: Encode>() {}
fn assert_decode<T: for<'a> Decode<'a>>() {}

fn main() {
    assert_encode::<Legal>();
    assert_decode::<Legal>();
}
