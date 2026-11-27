//! Mutually exclusive `#[cfg]` declarations that only collide when both are
//! active compile while the inactive branch is off, through the SDK facade.
#![allow(unexpected_cfgs)]

use dreamvm::imports::beam_module;

#[beam_module("cfg_probe")]
mod cfg_probe {
    #[import]
    #[cfg(any())]
    pub fn probe(x: i64) -> i64;
    #[import]
    pub fn probe_prepare(x: i64) -> i64;

    #[import]
    #[cfg(any())]
    pub fn target(x: i64) -> i64;
    #[import]
    #[cfg(feature = "never_enabled")]
    pub fn target(x: i64) -> i64;
}

fn main() {}
