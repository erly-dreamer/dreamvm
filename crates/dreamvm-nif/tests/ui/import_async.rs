// #[import] fn cannot be async: the eval/apply hop is runtime-driven.
use dreamvm_nif::beam_module;

#[beam_module("Elixir.Mod")]
mod m {
    #[import]
    async fn f(x: i64) -> i64;
}

fn main() {}
