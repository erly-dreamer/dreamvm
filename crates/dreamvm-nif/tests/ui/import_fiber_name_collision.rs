use dreamvm_nif::beam_module;

#[beam_module("Elixir.Mod")]
mod api {
    #[import]
    fn fetch() -> i64;

    #[import(inline)]
    fn fetch_fiber() -> i64;
}

fn main() {}
