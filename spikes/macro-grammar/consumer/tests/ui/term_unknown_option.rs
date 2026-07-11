// Unknown #[term(..)] option.
use consumer::{Decode, Encode};

#[derive(Encode, Decode)]
#[term(recrod)]
struct Point {
    x: i64,
}

fn main() {}
