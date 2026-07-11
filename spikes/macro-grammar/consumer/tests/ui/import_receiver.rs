// Imports cannot take `self`.
use consumer::beam_module;

#[beam_module("Elixir.Mod")]
mod m {
    #[import]
    fn f(&self, x: i64) -> i64;
}

fn main() {}
