// Module string must be `Elixir.Foo` or a lowercase erlang atom.
use dreamvm_nif::beam_module;

#[beam_module("not a module")]
mod bad {
    #[import]
    fn f(x: i64) -> i64;
}

fn main() {}
