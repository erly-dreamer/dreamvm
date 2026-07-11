// Untagged variants must be newtype (single unnamed field).
use consumer::Decode;

#[derive(Decode)]
#[term(untagged)]
enum Inbound {
    A(i64),
    B { x: i64 },
}

fn main() {}
