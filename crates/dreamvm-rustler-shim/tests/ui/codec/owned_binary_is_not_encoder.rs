use rustler::{Encoder, OwnedBinary};

fn assert_encoder<T: Encoder>() {}

fn main() {
    assert_encoder::<OwnedBinary>();
}
