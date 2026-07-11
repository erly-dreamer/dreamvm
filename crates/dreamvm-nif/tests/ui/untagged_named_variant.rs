// Untagged variants must be newtype (exactly one unnamed field): the wire term
// is decoded structurally into the inner type, so a named variant has nothing
// to decode into.
use dreamvm_nif::Decode;

#[derive(Decode)]
#[term(untagged)]
enum Inbound {
    A(i64),
    B { x: i64 },
}

fn main() {}
