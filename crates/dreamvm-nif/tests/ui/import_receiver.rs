// #[import] fn cannot take `self`: a BEAM import is a free MFA.
use dreamvm_nif::beam_module;

#[beam_module("Elixir.Mod")]
mod m {
    #[import]
    fn f(&self, x: i64) -> i64;
}

fn main() {}
