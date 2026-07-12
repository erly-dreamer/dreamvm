use dreamvm_nif::beam_module;

#[beam_module("Elixir.Mod")]
mod imported {
    #[import]
    fn lookup(key: String) -> Result<String, String>;
}

fn main() {}
