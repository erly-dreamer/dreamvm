// Imports cannot be async.
use consumer::beam_module;

#[beam_module("Elixir.Mod")]
mod m {
    #[import]
    async fn f(x: i64) -> i64;
}

fn main() {}
