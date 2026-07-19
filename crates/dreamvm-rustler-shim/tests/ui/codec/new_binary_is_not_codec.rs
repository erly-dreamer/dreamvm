use rustler::{Decoder, Encoder, NewBinary};

fn assert_encoder<T: Encoder>() {}
fn assert_decoder<T: Decoder<'static>>() {}

fn main() {
    assert_encoder::<NewBinary<'static>>();
    assert_decoder::<NewBinary<'static>>();
}
