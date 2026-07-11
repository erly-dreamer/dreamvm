// `inline` and `eval` are mutually exclusive rungs.
use dreamvm_nif::beam_module;

#[beam_module("Elixir.Mod")]
mod m {
    #[import(inline, eval)]
    fn f(x: i64) -> i64;
}

fn main() {}
