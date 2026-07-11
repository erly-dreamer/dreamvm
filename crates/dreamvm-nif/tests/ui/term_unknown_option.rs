// An unknown `#[term(..)]` option names the valid set (here: a typo `recrod`
// for the record shape, which is spelled `tuple` + `tag`).
use dreamvm_nif::{Decode, Encode};

#[derive(Encode, Decode)]
#[term(recrod)]
struct Point {
    x: i64,
}

fn main() {}
