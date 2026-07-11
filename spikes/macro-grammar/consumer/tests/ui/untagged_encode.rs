// Deriving Encode on an untagged union is decode-only and must be rejected.
use consumer::{Decode, Encode};

#[derive(Encode, Decode)]
#[term(untagged)]
enum Inbound {
    A(i64),
    B(String),
}

fn main() {}
