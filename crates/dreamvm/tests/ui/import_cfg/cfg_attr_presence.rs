//! A `#[cfg_attr(pred, cfg(inner))]` gate disables its declaration exactly
//! when both predicates hold, and a `#[cfg_attr(all(), deprecated)]` helper
//! attribute compiles even under `deny(unused_attributes, deprecated)` —
//! callable-facing attributes stay off the registration static and the
//! inventory submission.
#![deny(unused_attributes, deprecated)]
#![allow(unexpected_cfgs)]

use dreamvm::imports::beam_module;

#[beam_module("cfg_probe")]
mod cfg_probe {
    #[import]
    #[cfg_attr(all(), cfg(any()))]
    pub fn probe(x: i64) -> i64;
    #[import]
    pub fn probe_prepare(x: i64) -> i64;

    #[import]
    #[cfg_attr(all(), deprecated)]
    pub fn stale(x: i64) -> i64;
}

fn main() {}
