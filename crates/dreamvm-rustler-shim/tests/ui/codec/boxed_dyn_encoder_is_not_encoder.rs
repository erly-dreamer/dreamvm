use rustler::Encoder;

fn assert_encoder<T: Encoder>() {}

fn main() {
    assert_encoder::<Box<dyn Encoder>>();
}
