// `#[term(untagged)]` is decode-only: encoding is ambiguous by construction, so
// deriving `Encode` on an untagged union is rejected.
use dreamvm_nif::{Decode, Encode};

#[derive(Encode, Decode)]
#[term(untagged)]
enum Inbound {
    A(i64),
    B(String),
}

fn main() {}
