// `#[derive(DecodeRef)]` needs every field to borrow. `String` is owned-only
// (its zero-copy borrow is `&str`), so a `String` field is a clear trait-bound
// error naming the field -- the newcomer is pointed at `Decode` / `&str`.
use dreamvm_nif::DecodeRef;

#[derive(DecodeRef)]
struct Bad<'a> {
    name: &'a str,
    owned: String,
}

fn main() {}
