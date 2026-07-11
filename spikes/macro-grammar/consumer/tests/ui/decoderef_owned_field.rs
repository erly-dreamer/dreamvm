// DecodeRef needs every field to borrow; `OnlyOwned` is Decode-only.
use consumer::{DecodeRef, OnlyOwned};

#[derive(DecodeRef)]
struct Bad<'a> {
    name: &'a str,
    owned: OnlyOwned,
}

fn main() {}
