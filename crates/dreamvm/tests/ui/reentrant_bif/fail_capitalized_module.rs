use dreamvm::bif::{bif, bif_module};
use dreamvm::imports::beam_module;

#[bif(module = "NativeProbe.Math")]
fn add(a: u32, b: u32) -> u32 {
    a + b
}

bif_module!("NativeProbe.Group");

#[beam_module("NativeProbe.Import")]
mod imports {}

fn main() {}
