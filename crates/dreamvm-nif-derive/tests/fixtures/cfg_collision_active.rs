//! Two declarations whose collision fires in this build fail with the
//! deferred compile-time diagnostic instead of a confusing duplicate item.
#![allow(unexpected_cfgs)]

use dreamvm_nif::beam_module;

#[beam_module("cfg_probe")]
mod cfg_probe {
    #[import]
    #[cfg(not(any()))]
    fn probe(x: i64) -> i64;
    #[import]
    fn probe_prepare(x: i64) -> i64;
}

fn main() {}
