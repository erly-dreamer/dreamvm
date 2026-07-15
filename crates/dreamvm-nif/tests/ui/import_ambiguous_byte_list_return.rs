use dreamvm_nif::beam_module;

#[beam_module("Elixir.Mod")]
mod imported {
    #[import]
    fn produce() -> Vec<u8>;
}

fn main() {}
