// Unknown #[import] option.
use consumer::beam_module;

#[beam_module("Elixir.Mod")]
mod m {
    #[import(cached)]
    fn f(x: i64) -> i64;
}

fn main() {}
