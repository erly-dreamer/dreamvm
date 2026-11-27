//! Mutually exclusive `#[cfg]` declarations that only collide when both are
//! active must compile while the inactive branch is off.
#![allow(unexpected_cfgs)]

use dreamvm_nif::beam_module;

#[beam_module("cfg_probe")]
mod cfg_probe {
    #[import]
    #[cfg(any())]
    fn probe(x: i64) -> i64;
    #[import]
    fn probe_prepare(x: i64) -> i64;

    #[import]
    #[cfg(any())]
    fn target(x: i64) -> i64;
    #[import]
    #[cfg(feature = "never_enabled")]
    fn target(x: i64) -> i64;
}

fn main() {}
