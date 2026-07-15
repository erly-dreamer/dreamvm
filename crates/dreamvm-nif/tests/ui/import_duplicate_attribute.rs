use dreamvm_nif::beam_module;

#[beam_module("erlang")]
mod beam {
    #[import]
    #[import(inline)]
    fn length(value: Vec<u8>) -> u64;
}

fn main() {}
